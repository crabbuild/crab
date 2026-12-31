import { chooseSelectOption } from "./select";
import { expect, test, type Page } from "@playwright/test";
import {
  expectNoAccessibilityViolations,
  selectDarkTheme,
} from "./accessibility";
import type {
  AuditEvent,
  BillingInvoice,
  BillingPendingPeriod,
  Invitation,
  MemberRepositoryAccess,
  OrganizationMembership,
  Organization,
  OrganizationProjectPolicy,
  OrganizationRole,
  Reinstatement,
} from "@/lib/contracts";

const id = "01900000-0000-7000-8000-000000000010";
const alice = "01900000-0000-7000-8000-000000000011";
const bob = "01900000-0000-7000-8000-000000000012";
const root = `/-/organizations/${id}`;
async function fixture(page: Page) {
  const state: {
    organization: Organization;
    role: OrganizationRole;
    members: OrganizationMembership[];
    invitation: Invitation | null;
    reinstatement?: Reinstatement;
    writes: unknown[];
    fail: boolean;
    metadataVisible: boolean;
    packagesEnabled: boolean;
    projectPolicy: OrganizationProjectPolicy;
    policy: {
      version: number;
      member_creation: boolean;
      member_creation_visibility: "private" | "public" | "any";
      member_transfer: boolean;
      member_deletion: boolean;
      private_forks: boolean;
      member_visibility: boolean;
      s3_access: boolean;
      baseline: "read" | "write" | "admin" | null;
      default_branch: string;
    };
  } = {
    organization: {
      id,
      handle: "crab-engineering",
      name: "Crab engineering",
      description: "Repository collaboration",
      version: 1,
      created_at_ms: 1700000000000,
      updated_at_ms: 1700000000000,
    },
    role: "owner",
    members: [
      {
        actor: alice,
        role: "owner",
        version: 1,
        profile: { id: alice, handle: "alice", name: "Alice" },
      },
    ],
    invitation: null,
    writes: [],
    fail: false,
    metadataVisible: true,
    packagesEnabled: true,
    policy: {
      version: 0,
      member_creation: false,
      member_creation_visibility: "private",
      member_transfer: false,
      member_deletion: false,
      private_forks: false,
      member_visibility: false,
      s3_access: true,
      baseline: null,
      default_branch: "main",
    },
    projectPolicy: {
      version: 0,
      role: "read",
      affected_projects: 1,
      scope: "fixture-scope",
    },
  };
  await page.route("**/api/**", async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    const path = url.pathname;
    const method = request.method();
    if (path === "/api/notifications/unread")
      return route.fulfill({ json: { unread: false } });
    if (path === "/api/session")
      return route.fulfill({
        json: {
          authenticated: true,
          mode: "oidc",
          csrf: "csrf",
          user: { issuer: "fixture", subject: "alice", name: "Alice" },
        },
      });
    if (path === "/api/repos")
      return route.fulfill({ json: { repositories: [] } });
    if (
      method === "GET" &&
      path ===
        `/api/owners/${encodeURIComponent(state.organization.handle)}/package-registries`
    )
      return route.fulfill({
        json: { items: [], next_slug: null, registries: [], stats: {} },
      });
    if (method === "GET" && /^\/api\/repos\/[^/]+\/[^/]+\/star$/.test(path))
      return route.fulfill({ json: { count: 0, starred: false, version: 0 } });
    if (method !== "GET") {
      expect(request.headers()["x-csrf-token"]).toBe("csrf");
      state.writes.push(request.postDataJSON());
      if (state.fail)
        return route.fulfill({
          status: 409,
          json: {
            error: {
              code: "conflict",
              message: "This invitation changed; reload before saving",
            },
          },
        });
    }
    const base = `/api/organizations/${id}`;
    if (path === `${base}/billing`)
      return route.fulfill({
        json: {
          status: "disabled",
          plan: null,
          usage: null,
          invoices: [],
          can_manage_payment: false,
          can_set_up: false,
          collection_paused: false,
          pending_period: null,
          cancellation_at: null,
          export_ends_at: null,
          accepted_plan_revision: null,
          activated_at: null,
          current_usage: null,
          export_download_gib: null,
        },
      });
    if (path === `${base}/project-policy`)
      return route.fulfill({ json: state.projectPolicy });
    if (path === `${base}/projects/commands` && method === "POST") {
      const { command } = request.postDataJSON();
      expect(command.kind).toBe("set_default_access");
      const { version, scope } = state.projectPolicy;
      if (command.version !== version || command.scope !== scope)
        return route.fulfill({
          json: {
            outcome: "rejected",
            reason:
              "The default role or affected Projects changed. Review the current settings before saving.",
          },
        });
      state.projectPolicy = {
        ...state.projectPolicy,
        role: command.role,
        version: version + 1,
      };
      return route.fulfill({
        json: { outcome: "applied", project: null, version: version + 1 },
      });
    }
    if (path === `${base}/repository-policy`) {
      if (method === "PUT") {
        const input = request.postDataJSON();
        expect(input.version).toBe(state.policy.version);
        state.policy = { ...input, version: input.version + 1 };
      }
      return route.fulfill({ json: state.policy });
    }
    if (path === `/api/organizations/by-handle/${state.organization.handle}`) {
      if (!state.metadataVisible) return route.fulfill({ status: 404 });
      return route.fulfill({
        json: {
          organization: state.organization,
          package_registries: state.packagesEnabled,
          role: state.role,
          actor: alice,
        },
      });
    }
    if (path === base) {
      if (method === "PATCH") {
        const input = request.postDataJSON() as Partial<Organization>;
        if (input.version !== state.organization.version)
          return route.fulfill({
            status: 409,
            json: {
              error: {
                code: "conflict",
                message: "Organization profile changed",
              },
            },
          });
        state.organization = {
          ...state.organization,
          ...(request.postDataJSON() as Partial<Organization>),
          version: state.organization.version + 1,
        };
        return route.fulfill({ json: state.organization });
      }
      return route.fulfill({
        json: {
          organization: state.organization,
          package_registries: state.packagesEnabled,
          role: state.role,
          actor: alice,
        },
      });
    }
    if (path === `${base}/members`)
      return route.fulfill({
        json: {
          items: state.members,
          next: null,
          revision: state.organization.version,
          can_manage: state.role === "owner",
        },
      });
    if (path === `${base}/members/${alice}` && method === "GET") {
      const { role, version } = state.members[0];
      return route.fulfill({
        json: { member: { actor: alice, role, active: true, version } },
      });
    }
    if (path === `${base}/members/removal` && method === "POST")
      return route.fulfill({
        status: 400,
        json: {
          error: {
            code: "invalid_request",
            message: "An organization must retain at least one owner",
          },
        },
      });
    if (path === `${base}/invitations/candidates`)
      return route.fulfill({
        json: {
          items: [{ id: bob, name: "Bob", handle: "bob" }],
          truncated: false,
        },
      });
    if (path === `${base}/invitations`)
      return route.fulfill({
        json: {
          items:
            state.invitation?.state === "pending"
              ? [
                  {
                    invitation: state.invitation,
                    profile: { id: bob, name: "Bob", handle: "bob" },
                  },
                ]
              : [],
          next: null,
          revision: 1,
        },
      });
    if (path === `${base}/invitations/${bob}`) {
      if (method === "GET")
        return route.fulfill({
          json: {
            organization: state.organization,
            invitation: state.invitation,
            reinstatement: state.reinstatement,
          },
        });
      if (method === "PUT") {
        const input = request.postDataJSON() as {
          version: number;
          role: OrganizationRole;
          reinstate_version?: number;
        };
        state.invitation = {
          recipient: bob,
          role: input.role,
          member_version: input.reinstate_version ?? 0,
          version: input.version + 1,
          state: "pending",
          created_at_ms: Date.now(),
          expires_at_ms: Date.now() + 7 * 86400000,
          reinstates: input.reinstate_version !== undefined,
        };
      }
      if (method === "DELETE" && state.invitation)
        state.invitation = {
          ...state.invitation,
          version: state.invitation.version + 1,
          state: "cancelled",
        };
      return route.fulfill({ json: state.invitation });
    }
    if (path === `${base}/invitation`) {
      if (method === "POST" && state.invitation) {
        const input = request.postDataJSON() as { accept: boolean };
        state.invitation = {
          ...state.invitation,
          state: input.accept ? "accepted" : "declined",
          version: state.invitation.version + 1,
        };
        return route.fulfill({ json: state.invitation });
      }
      return route.fulfill({
        json: {
          organization: state.metadataVisible ? state.organization : null,
          invitation: state.invitation,
        },
      });
    }
    if (path.startsWith("/api/actors/by-handle/") || path === "/api/profile")
      return route.fulfill({ status: 404 });
    throw new Error(`Unexpected request: ${method} ${path}`);
  });
  return state;
}

test("owners can open Billing and estimate the proposed plan", async ({
  page,
}) => {
  const state = await fixture(page);
  await page.goto(`${root}?tab=settings`);
  const settings = page.getByRole("navigation", {
    name: "Organization settings",
  });
  await settings.getByRole("link", { name: "Billing overview" }).click();
  await expect(
    page.getByText("Managed billing is unavailable on this server"),
  ).toBeVisible();
  await page.getByRole("link", { name: "View plan preview" }).click();
  await expect(
    settings.getByRole("link", { name: "Plan", exact: true }),
  ).toHaveAttribute("aria-current", "page");
  await expect(page.getByText("Proposed pricing")).toBeVisible();
  const storage = page.getByRole("textbox", {
    name: "Retained storage (GiB-month)",
  });
  await storage.fill("2500");
  await page.getByRole("textbox", { name: "Downloads (GiB)" }).fill("3000");
  await expect(page.getByText("$371.50", { exact: true })).toBeVisible();
  await storage.fill("1000");
  await expect(page.getByText("$296.50", { exact: true })).toBeVisible();
  await storage.fill("-1");
  await expect(storage).toHaveAttribute("aria-invalid", "true");
  await expect(page.getByText("Estimated total")).toHaveCount(0);
  await storage.fill("250.1");
  await page.getByRole("textbox", { name: "Downloads (GiB)" }).fill("250");
  await expect(page.getByText("$39.01", { exact: true })).toBeVisible();
  await expectNoAccessibilityViolations(page);

  await page.setViewportSize({ width: 390, height: 844 });
  await selectDarkTheme(page);
  await expectNoAccessibilityViolations(page);
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth),
  ).toBeLessThanOrEqual(390);
  await page
    .getByRole("navigation", { name: "Billing settings" })
    .getByRole("link", { name: "Billing overview" })
    .click();
  await expect(
    page.getByRole("heading", { name: "Billing overview" }),
  ).toBeVisible();
  expect(state.writes).toEqual([]);
});

test("members cannot open organization billing views", async ({ page }) => {
  const state = await fixture(page);
  state.role = "member";
  for (const tab of ["billing", "billing-plan", "billing&view=invoices"]) {
    await page.goto(`${root}?tab=${tab}`);
    await expect(
      page.getByText("This organization page is unavailable."),
    ).toBeVisible();
    await expect(
      page.getByRole("navigation", { name: "Organization settings" }),
    ).toHaveCount(0);
  }
});

test("invoice history recovers payments and keeps repository pages in the selected UTC month", async ({
  page,
}) => {
  await fixture(page);
  await page.clock.install();
  await page.setViewportSize({ width: 390, height: 844 });
  const invoice: BillingInvoice = {
    period_start: 1793491200,
    period_end: 1796083200,
    status: "open",
    total_cents: 3900,
    credited_cents: 0,
    standalone_refund_cents: 0,
    dispute_status: null,
    disputed_cents: null,
    next_payment_at: 1796256000,
    payment_issue: "action_required",
  };
  let denied = false;
  await page.route(`**/api/organizations/${id}/billing/invoices*`, (route) => {
    if (denied)
      return route.fulfill({
        status: 403,
        json: { error: { message: "Access denied" } },
      });
    const after = new URL(route.request().url()).searchParams.get("after");
    if (after === null)
      return route.fulfill({ json: { items: [invoice], next: "older_1" } });
    expect(after).toBe("older_1");
    return route.fulfill({
      json: {
        items: [
          {
            ...invoice,
            period_start: 1790812800,
            period_end: 1793491200,
            total_cents: 4400,
          },
        ],
        next: null,
      },
    });
  });
  await page.route(`**/api/organizations/${id}/billing/usage*`, (route) => {
    if (denied)
      return route.fulfill({
        status: 403,
        json: { error: { message: "Access denied" } },
      });
    const params = new URL(route.request().url()).searchParams;
    expect(params.get("period_start")).toBe("1790812800");
    const after = params.get("after");
    expect([null, "usage_1"]).toContain(after);
    return route.fulfill({
      json: {
        period_start: 1790812800,
        period_end: 1793491200,
        items: [
          {
            repository: id,
            name: after ? "older-assets" : "old-repo",
            downloaded_gib: "1.000",
            export_download_gib: null,
            native_git_gib: null,
            native_lfs_gib: null,
            native_xet_gib: null,
            storage_observed_at: null,
          },
        ],
        next: after ? null : "usage_1",
      },
    });
  });
  await page.goto(`${root}?tab=billing&view=invoices`);
  await expect(page.getByText("Payment requires action")).toBeVisible();
  await expect(page.getByText(/Next payment/)).toBeVisible();
  const resolve = page.getByRole("button", {
    name: /Resolve payment for Nov 1/,
  });
  await page.route(
    `**/api/organizations/${id}/billing/invoices/payment`,
    (route) => {
      expect(route.request().method()).toBe("POST");
      expect(route.request().headers()["x-csrf-token"]).toBe("csrf");
      expect(route.request().postDataJSON()).toEqual({
        period_start: invoice.period_start,
      });
      return route.fulfill({
        json: { url: "https://billing.stripe.com/not-an-invoice" },
      });
    },
  );
  await resolve.press("Enter");
  await expect(
    page.getByRole("alert").filter({ hasText: "Could not open this invoice" }),
  ).toBeVisible();
  await expectNoAccessibilityViolations(page);
  invoice.status = "paid";
  invoice.payment_issue = null;
  invoice.next_payment_at = null;
  await page.clock.fastForward(30_000);
  await expect(page.getByText("paid", { exact: true })).toBeVisible();
  await expect(resolve).toHaveCount(0);
  await expect(page.getByText(/Could not open this invoice/)).toHaveCount(0);
  await expect(page.getByText("Payment requires action")).toHaveCount(0);
  await expect(page.getByText(/Next payment/)).toHaveCount(0);
  await page.getByRole("button", { name: "Older invoices" }).click();
  await expect(page.getByText("$44.00")).toBeVisible();
  await page
    .getByRole("button", { name: /View repository usage/ })
    .press("Enter");
  await expect(page.getByText("old-repo")).toBeVisible();
  await page.getByRole("button", { name: "Next page" }).click();
  await expect(page.getByText("older-assets")).toBeVisible();
  await page.getByRole("button", { name: "First page" }).click();
  await expect(page.getByText("old-repo")).toBeVisible();
  await expectNoAccessibilityViolations(page);
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth),
  ).toBeLessThanOrEqual(390);
  await page.getByRole("button", { name: "Latest invoices" }).click();
  await expect(page.getByText("$39.00")).toBeVisible();
  await page.getByRole("button", { name: "Older invoices" }).click();
  await page.getByRole("button", { name: /View repository usage/ }).click();
  await expect(page.getByText("old-repo")).toBeVisible();
  denied = true;
  await page.getByRole("button", { name: "Next page" }).click();
  await expect(page.getByText("Unable to load this view")).toBeVisible();
  await expect(page.getByText("$44.00")).toHaveCount(0);
  await expect(page.getByText("old-repo")).toHaveCount(0);
});

test("a payment settled on Stripe refreshes the stale invoice before navigation", async ({
  page,
}) => {
  await fixture(page);
  let status = "open";
  const invoices = `**/api/organizations/${id}/billing/invoices`;
  await page.route(invoices, (route) => {
    const item: BillingInvoice = {
      period_start: 1793491200,
      period_end: 1796083200,
      status,
      total_cents: 3900,
      credited_cents: 0,
      standalone_refund_cents: 0,
      dispute_status: null,
      disputed_cents: null,
      next_payment_at: null,
      payment_issue: null,
    };
    return route.fulfill({ json: { items: [item], next: null } });
  });
  await page.route(`${invoices}/payment`, (route) => {
    status = "paid";
    return route.fulfill({ status: 409 });
  });
  await page.goto(`${root}?tab=billing&view=invoices`);
  const payment = page.getByRole("button", { name: /View invoice on Stripe/ });
  await payment.click();
  await expect(page.getByText("paid", { exact: true })).toBeVisible();
  await expect(payment).toHaveCount(0);
  await expect(page.getByText(/Could not open this invoice/)).toHaveCount(0);
});

test("billing displays service usage and issued invoice amounts separately", async ({
  page,
}) => {
  await fixture(page);
  let cancellationAt: number | null = null;
  let storageReady = true;
  let collectionPaused = true;
  let pending: BillingPendingPeriod | null = {
    period_start: 1790812800,
    period_end: 1793491200,
    status: "usage_review",
  };
  let status: "active" | "export" | "canceled" = "active";
  await page.route(`**/api/organizations/${id}/billing`, (route) =>
    route.fulfill({
      json: {
        status,
        plan: {
          team_cents: 3900,
          storage_cents_per_gib_month: 5,
          download_cents_per_gib: 8,
          included_storage_gib_months: 250,
          included_download_gib: 250,
          export_days: 30,
        },
        usage: {
          period_start: 1793491200,
          period_end: 1796083200,
          measured_through: 1796083200,
          storage_gib_months: "1000.000",
          download_gib: "3000.000",
          estimate_cents: 29650,
        },
        invoices: [
          {
            period_start: 1793491200,
            period_end: 1796083200,
            status: "paid",
            total_cents: 37150,
            credited_cents: 250,
            standalone_refund_cents: 500,
            dispute_status: "under_review",
            disputed_cents: 1200,
            next_payment_at: null,
            payment_issue: null,
          },
        ],
        can_manage_payment: true,
        can_set_up: false,
        collection_paused: collectionPaused,
        pending_period: pending,
        cancellation_at: cancellationAt,
        export_ends_at:
          cancellationAt === null ? null : cancellationAt + 30 * 86400,
        accepted_plan_revision: 1,
        activated_at: 1790812800,
        current_usage:
          status === "active"
            ? {
                period_start: 1796083200,
                period_end: 1798761600,
                observed_through: 1796256000,
                download_observed_at: 1796255900,
                download_gib: "12.000",
                remaining_download_gib: "238.000",
                storage_gib_months: storageReady ? "279.000" : null,
                remaining_storage_gib_months: storageReady ? "0.000" : null,
                estimate_cents: storageReady ? 4045 : null,
              }
            : null,
        export_download_gib: "4.000",
      },
    }),
  );
  await page.clock.install();
  await page.goto(`${root}?tab=billing`);
  await expect(
    page.getByRole("alert").filter({ hasText: "New invoices are on hold" }),
  ).toBeVisible();
  await expect(page.getByText("Latest verified month")).toBeVisible();
  await expect(page.getByText("1000.000 GiB-month")).toBeVisible();
  await expect(page.getByText("12.000 GiB", { exact: true })).toBeVisible();
  await expect(page.getByText("238.000 GiB", { exact: true })).toBeVisible();
  await expect(
    page.getByText("279.000 GiB-month", { exact: true }),
  ).toBeVisible();
  await expect(page.getByText("$40.45", { exact: true })).toBeVisible();
  await expect(page.getByText("$296.50", { exact: true })).toBeVisible();
  await expect(page.getByText("$371.50", { exact: true })).toBeVisible();
  await expect(page.getByText("$2.50 credited")).toBeVisible();
  await expect(page.getByText("$5.00 refunded")).toBeVisible();
  await expect(page.getByText("$12.00 dispute · under review")).toBeVisible();
  await expect(page.getByText("Free export downloads")).toBeVisible();
  await expect(page.getByText("4.000 GiB", { exact: true })).toBeVisible();
  await expect(page.getByText("paid", { exact: true })).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Manage payment details" }),
  ).toBeVisible();
  await page.route(`**/api/organizations/${id}/billing/invoices`, (route) =>
    route.fulfill({ json: { items: [], next: null } }),
  );
  await page.getByRole("link", { name: "View invoice history" }).click();
  await expect(
    page.getByRole("heading", { name: "Invoice history" }),
  ).toBeVisible();
  await page.getByRole("link", { name: "Back to billing" }).click();
  await expect(page.getByText("$371.50", { exact: true })).toBeVisible();
  await page.route(`**/api/organizations/${id}/billing/usage`, (route) =>
    route.fulfill({
      json: {
        period_start: 1796083200,
        period_end: 1798761600,
        next: null,
        items: [
          {
            repository: id,
            name: "artifacts",
            downloaded_gib: "128.000",
            export_download_gib: "4.000",
            native_git_gib: "1.000",
            native_xet_gib: "4.000",
            native_lfs_gib: null,
            storage_observed_at: 1797033600,
          },
        ],
      },
    }),
  );
  await page.getByText("Usage by repository").click();
  const repository = page.getByRole("row", { name: /artifacts/ });
  await expect(repository.getByText("128.000 GiB")).toBeVisible();
  await expect(repository.getByText("4.000 GiB free export")).toBeVisible();
  await expect(repository.getByText("Unavailable")).toBeVisible();
  await page.route(`**/api/organizations/${id}/billing/cancel`, (route) => {
    expect(route.request().method()).toBe("POST");
    expect(route.request().headers()["x-csrf-token"]).toBe("csrf");
    cancellationAt = 1798761600;
    return route.fulfill({
      json: {
        cancellation_at: cancellationAt,
        export_ends_at: cancellationAt + 30 * 86400,
      },
    });
  });
  await page.getByRole("button", { name: "Schedule cancellation" }).click();
  await page.getByRole("button", { name: "Confirm cancellation" }).click();
  await expect(page.getByText(/Cancellation effective/)).toBeVisible();
  await expect(page.getByText(/Export access ends/)).toBeVisible();
  await page.getByRole("link", { name: "View plan" }).click();
  await expect(page.getByText("Test pricing")).toBeVisible();
  storageReady = false;
  await page.goto(`${root}?tab=billing`);
  await expect(page.getByText("Awaiting usage", { exact: true })).toHaveCount(
    3,
  );
  await expect(page.getByText("12.000 GiB", { exact: true })).toBeVisible();
  await expect(page.getByText("$371.50", { exact: true })).toBeVisible();
  await page.setViewportSize({ width: 390, height: 844 });
  await expect(page.getByText("New invoices are on hold")).toBeVisible();
  await expect(
    page.getByText(/Pending billing for Oct 1, 2026 to Oct 31, 2026 UTC/),
  ).toBeVisible();
  await expect(page.getByText(/review the usage records/)).toBeVisible();
  await expectNoAccessibilityViolations(page);
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth),
  ).toBeLessThanOrEqual(390);
  collectionPaused = false;
  pending.status = "reconciling_invoice";
  await page.clock.fastForward(30_000);
  await expect(page.getByText("New invoices are on hold")).toHaveCount(0);
  await expect(
    page.getByText(/confirming the invoice with Stripe/),
  ).toBeVisible();
  pending = null;
  await page.clock.fastForward(30_000);
  await expect(page.getByText(/Pending billing for/)).toHaveCount(0);
  await expect(page.getByText("$371.50", { exact: true })).toBeVisible();
  status = "export";
  await page.goto(`${root}?tab=billing`);
  await expect(page.getByText("Read-only export")).toBeVisible();
  status = "canceled";
  await page.reload();
  await expect(page.getByText(/Export access ended/)).toBeVisible();
});

test("organization owners save repository policy from settings", async ({
  page,
}) => {
  const state = await fixture(page);
  await page.goto(root);
  await page.getByRole("link", { name: "Settings", exact: true }).click();
  await page.getByRole("link", { name: "Member privileges" }).click();
  await page.getByLabel("Default branch for new repositories").fill("trunk");
  await page
    .getByRole("combobox", { name: "Who can create repositories" })
    .click();
  await page.getByRole("option", { name: "All organization members" }).click();
  await page
    .getByRole("combobox", { name: "Visibilities members can create" })
    .click();
  await page.getByRole("option", { name: "Public and private" }).click();
  await page
    .getByRole("combobox", { name: "Who can transfer repositories" })
    .click();
  await page
    .getByRole("option", {
      name: "Owners and members with repository Admin access",
    })
    .click();
  await page
    .getByRole("combobox", { name: "Who can delete repositories" })
    .click();
  await page
    .getByRole("option", {
      name: "Owners and members with repository Admin access",
    })
    .click();
  await page.setViewportSize({ width: 390, height: 844 });
  const basePermissions = page.getByRole("combobox", {
    name: "Base repository permissions",
  });
  await basePermissions.click();
  await page.getByRole("option", { name: "Admin", exact: true }).click();
  await page
    .getByRole("checkbox", { name: "Allow forking of private repositories" })
    .check();
  await page
    .getByRole("checkbox", {
      name: "Allow private forks in other organizations",
    })
    .check();
  await page
    .getByRole("checkbox", { name: "Allow S3 access to repositories" })
    .uncheck();
  const savePolicy = page.getByRole("button", {
    name: "Save repository policy",
  });
  const review = page.getByRole("dialog", {
    name: "Change base repository permissions?",
  });
  await savePolicy.click();
  await expect(review).toContainText("Change from None to Admin");
  await expectNoAccessibilityViolations(page);
  await review.getByRole("button", { name: "Cancel", exact: true }).click();
  await expect(basePermissions).toBeFocused();
  expect(state.writes).toHaveLength(0);
  await savePolicy.click();
  await review
    .getByRole("button", { name: "Change base permissions to Admin" })
    .click();
  await expect(page.getByText("Repository policy saved.")).toBeVisible();
  await expect(review).toHaveCount(0);
  expect(state.policy).toEqual({
    version: 1,
    member_creation: true,
    member_creation_visibility: "any",
    member_transfer: true,
    member_deletion: true,
    private_forks: true,
    external_forks: true,
    member_visibility: false,
    s3_access: false,
    baseline: "admin",
    default_branch: "trunk",
  });
  await expectNoAccessibilityViolations(page);
});

test("private fork settings respect the organization policy", async ({
  page,
}) => {
  const state = await fixture(page);
  const repo = {
    id: "01900000-0000-7000-8000-000000000020",
    owner: "org-crab",
    name: "library",
    organization_id: id,
    can_admin: true,
  };
  const settings = `/${repo.owner}/${repo.name}/settings`;
  const endpoint = `/api/repositories/${repo.id}/forking`;
  let forking = { version: 0, allowed: true };
  await page.route("**/api/**", async (route) => {
    const request = route.request();
    const { pathname } = new URL(request.url());
    if (pathname === "/api/repos") {
      return route.fulfill({
        json: {
          repositories: [
            {
              ...repo,
              forking: {
                ...forking,
                organization_allows: state.policy.private_forks,
              },
            },
          ],
        },
      });
    }
    if (pathname.endsWith("/refs"))
      return route.fulfill({ json: { head: null, refs: [] } });
    if (pathname.endsWith("/settings/merge-methods"))
      return route.fulfill({ json: { version: 0, enabled: ["merge_commit"] } });
    if (pathname === `/api/repos/${repo.owner}/${repo.name}/settings/releases`)
      return route.fulfill({
        json: { version: 0, lock_future_releases: false },
      });
    if (pathname === endpoint) {
      expect(request.method()).toBe("PUT");
      expect(request.headers()["x-csrf-token"]).toBe("csrf");
      expect(state.policy.private_forks).toBe(true);
      expect(request.postDataJSON()).toEqual({ allowed: false, version: 0 });
      forking = { allowed: false, version: 1 };
      return route.fulfill({ json: forking });
    }
    return route.fallback();
  });

  await page.goto(settings);
  const repositoryPolicy = page.getByRole("checkbox", {
    name: "Allow forking",
    exact: true,
  });
  await expect(repositoryPolicy).toBeDisabled();
  await expect(repositoryPolicy).not.toBeChecked();
  await page.goto(`${root}?tab=privileges`);
  const organizationPolicy = page.getByRole("checkbox", {
    name: "Allow forking of private repositories",
  });
  await organizationPolicy.click();
  await page.getByRole("button", { name: "Save repository policy" }).click();
  await expect(page.getByText("Repository policy saved.")).toBeVisible();
  await page.goto(settings);
  await expect(repositoryPolicy).toBeChecked();
  await repositoryPolicy.click();
  await page.getByRole("button", { name: "Save forking setting" }).click();
  await expect.poll(() => forking).toEqual({ version: 1, allowed: false });
  await page.reload();
  await expect(repositoryPolicy).toBeEnabled();
  await expect(repositoryPolicy).not.toBeChecked();
  await expectNoAccessibilityViolations(page);
});

test("organization owners delete and restore repositories", async ({
  page,
}) => {
  await fixture(page);
  await page.setViewportSize({ width: 390, height: 844 });
  const repo = {
    id: "01900000-0000-7000-8000-000000000021",
    owner: "org-crab",
    name: "library",
    organization_id: id,
    can_admin: true,
    archive_version: 0,
  };
  const repository = `/${repo.owner}/${repo.name}`;
  const deletion = `/api/repositories/${repo.id}/deletion`;
  const deleted = `/api/organizations/${id}/deleted-repositories`;
  const deletedAt = Date.now();
  let submission: { request_id: string } | null = null;
  let removed = false;
  await page.route("**/api/**", async (route) => {
    const request = route.request();
    const { pathname } = new URL(request.url());
    if (pathname === "/api/repos")
      return route.fulfill({ json: { repositories: removed ? [] : [repo] } });
    if (pathname.endsWith("/refs"))
      return route.fulfill({ json: { head: null, refs: [] } });
    if (pathname.endsWith("/settings/merge-methods"))
      return route.fulfill({ json: { version: 0, enabled: ["merge_commit"] } });
    if (pathname.endsWith("/pulls/recent-pushes"))
      return route.fulfill({ json: { items: [] } });
    if (pathname.endsWith("/releases"))
      return route.fulfill({ json: { items: [], next: null } });
    if (pathname === deletion) {
      if (request.method() === "GET")
        return route.fulfill({
          json: { version: 0, can_delete: true, forks: 1 },
        });
      expect(request.method()).toBe("DELETE");
      expect(request.headers()["x-csrf-token"]).toBe("csrf");
      if (!submission) {
        submission = request.postDataJSON();
        expect(submission).toEqual({
          request_id: expect.any(String),
          version: 0,
          confirmation: "org-crab/library",
        });
        removed = true;
        return route.abort("failed");
      }
      expect(request.postDataJSON()).toEqual(submission);
      return route.fulfill({ json: { organization: id } });
    }
    if (pathname === deleted) {
      return route.fulfill({
        json: {
          items: removed
            ? [
                {
                  ...repo,
                  deletion_id: submission?.request_id,
                  deleted_at_ms: deletedAt,
                  expires_at_ms: deletedAt + 90 * 86_400_000,
                  can_restore: true,
                  forks: 1,
                },
              ]
            : [],
          next: null,
        },
      });
    }
    if (pathname === `${deleted}/${repo.id}`) {
      expect(request.method()).toBe("PUT");
      expect(request.headers()["x-csrf-token"]).toBe("csrf");
      expect(request.postDataJSON()).toEqual({
        deletion_id: submission?.request_id,
      });
      removed = false;
      return route.fulfill({ json: repo });
    }
    return route.fallback();
  });

  await page.goto(`${repository}/settings`);
  await page.getByRole("button", { name: "Delete this repository" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("This also deletes 1 private fork.");
  const remove = dialog.getByRole("button", { name: "Delete repository" });
  await expect(remove).toBeDisabled();
  await dialog
    .getByLabel("Type org-crab/library to confirm deletion")
    .fill("org-crab/library");
  await remove.click();
  await expect(dialog.getByRole("alert")).toBeVisible();
  await remove.click();
  await expect(page).toHaveURL(/tab=repositories$/);
  await expect(
    page.getByRole("link", { name: "library", exact: true }),
  ).toHaveCount(0);
  await page.getByRole("link", { name: "Settings", exact: true }).click();
  await page
    .getByRole("link", { name: "Deleted repositories", exact: true })
    .click();
  await page.getByRole("button", { name: "Restore library" }).click();
  await expect(dialog).toContainText("Team grants need to be added again.");
  await expectNoAccessibilityViolations(page);
  await dialog.getByRole("button", { name: "Restore repository" }).click();
  await page.getByRole("status").getByRole("link", { name: "library" }).click();
  await expect(page).toHaveURL(new RegExp(`${repository}$`));
});

test("organization Project policy requires a new confirmation when the inheriting set changes", async ({
  page,
}) => {
  const state = await fixture(page);
  await page.goto(`${root}?tab=project-policy`);
  const access = page.getByRole("combobox", { name: "Default Project access" });
  const review = page.getByRole("button", { name: "Review change" });
  const dialog = page.getByRole("dialog", {
    name: "Change default Project access?",
  });
  const confirm = dialog.getByRole("button", {
    name: "Change default to No access",
  });

  await access.click();
  await page.getByRole("option", { name: "No access", exact: true }).click();
  await review.click();
  await expect(dialog).toContainText("This affects 1 existing Project");
  expect(state.writes).toHaveLength(0);
  state.projectPolicy = {
    ...state.projectPolicy,
    affected_projects: 2,
    scope: "updated-scope",
  };
  await confirm.click();
  await expect(
    page.getByRole("region", { name: "Project policy" }).getByRole("alert"),
  ).toContainText("affected Projects changed");
  await expect(access).toHaveText("Read");
  expect(state.projectPolicy.role).toBe("read");

  await access.click();
  await page.getByRole("option", { name: "No access", exact: true }).click();
  await review.click();
  await expect(dialog).toContainText("This affects 2 existing Projects");
  await confirm.click();
  await expect.poll(() => state.projectPolicy.role).toBe("none");
  await expect(access).toHaveText("No access");
  await expect(access).toBeEnabled();
  await expect(review).toBeDisabled();
});

test("audit filters submit the selected action with a repository name", async ({
  page,
}) => {
  await fixture(page);
  await page.route(`**/api/organizations/${id}/audit-log*`, (route) =>
    route.fulfill({ json: { items: [], next: null } }),
  );
  await page.goto(`${root}?tab=settings`);
  await page.getByRole("link", { name: "Audit log", exact: true }).click();
  const action = page.locator("#audit-action");
  await action.click();
  await page
    .getByRole("option", { name: "Repository access changed", exact: true })
    .click();
  await page.locator("#audit-repository").fill("library");
  await expect(action).toHaveText("Repository access changed");
  await page.getByRole("button", { name: "Apply filters" }).click();
  await expect(page).toHaveURL(
    /action=repository_access_changed.*repository=library/,
  );
});

test("audit invitation expiry identifies the system without relabeling missing actors", async ({
  page,
}) => {
  await fixture(page);
  const base: AuditEvent = {
    id: "expiry",
    occurred_at_ms: 1700000000000,
    action: "organization_invitation",
    actor: null,
    actor_profile: null,
    operator: false,
    account: bob,
    team: null,
    project: null,
    repository: null,
    detail: "Automatic expiry",
  };
  await page.route(`**/api/organizations/${id}/audit-log*`, (route) =>
    route.fulfill({
      json: {
        items: [
          base,
          {
            ...base,
            id: "unknown",
            action: "organization_membership",
            detail: "Missing actor",
          },
          {
            ...base,
            id: "operator",
            operator: true,
            detail: "Operator invitation",
          },
          {
            ...base,
            id: "sync",
            action: "team_group_sync",
            detail: "Managed projection",
          },
          {
            ...base,
            id: "human",
            actor: alice,
            actor_profile: { id: alice, name: "Alice", handle: "alice" },
            detail: "Human invitation",
          },
        ],
        next: null,
      },
    }),
  );
  await page.goto(`${root}?tab=audit`);
  const table = page.getByRole("table", { name: "Audit events" });
  for (const [detail, actor] of [
    ["Automatic expiry", "System"],
    ["Missing actor", "Account unavailable"],
    ["Operator invitation", "Operator"],
    ["Managed projection", "SCIM"],
    ["Human invitation", "@alice"],
  ])
    await expect(
      table
        .getByRole("row")
        .filter({ hasText: detail })
        .getByRole("cell")
        .nth(1),
    ).toHaveText(actor);
});

test("owners see identity-provider management and blocked access in People", async ({
  page,
}) => {
  await fixture(page);
  await page.route(
    `**/api/organizations/${id}/members/${alice}/repository-access?*`,
    (route) =>
      route.fulfill({
        json: {
          account: "suspended",
          managed: true,
          items: [],
          next: null,
        } satisfies MemberRepositoryAccess,
      }),
  );
  await page.goto(`${root}?tab=people`);
  await page.getByRole("button", { name: "Actions for Alice" }).click();
  await page.getByRole("menuitem", { name: "View repository access" }).click();
  const dialog = page.getByRole("dialog", { name: "Repository access" });
  await expect(
    dialog.getByText("Provisioned by identity provider"),
  ).toBeVisible();
  await expect(dialog.getByRole("alert")).toContainText(
    "Sign-in and user Git credentials are blocked for this account",
  );
  await expectNoAccessibilityViolations(page);
});

test("owners find an outside collaborator, inspect grants, and invite them", async ({
  page,
}) => {
  const state = await fixture(page);
  const people = `/api/organizations/${id}/outside-collaborators`;
  const profile = { id: bob, name: "Bob", handle: "bob" };
  const key = "c".repeat(64);
  const repository = "01900000-0000-7000-8000-000000000021";
  await page.route(
    (url) => url.pathname === people,
    (route) => {
      const q = new URL(route.request().url()).searchParams.get("q");
      return route.fulfill({
        json: {
          items:
            !q || q === "bob"
              ? [{ key, name: profile.name, profile, repository_count: 1 }]
              : [],
          next: null,
          revision: 1,
        },
      });
    },
  );
  await page.route(
    (url) => url.pathname === `${people}/${key}/repositories`,
    (route) =>
      route.fulfill({
        json: {
          items: [
            {
              id: repository,
              owner: "org-crab",
              name: "library",
              access: "write",
            },
          ],
          next: null,
          revision: 1,
        },
      }),
  );
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(`${root}?tab=people`);
  await page.getByRole("link", { name: "Outside collaborators" }).click();
  const search = page.getByRole("search", {
    name: "Outside collaborator search",
  });
  await search.getByRole("searchbox").fill("missing");
  await search.getByRole("button", { name: "Search" }).click();
  await expect(page.getByText("No matching collaborators")).toBeVisible();
  await search.getByRole("searchbox").fill("bob");
  await search.getByRole("button", { name: "Search" }).click();
  const access = page.getByRole("button", {
    name: "View repository access for Bob",
  });
  await access.focus();
  await page.keyboard.press("Enter");
  const grants = page.getByRole("list", { name: "Collaborator repositories" });
  await expect(grants.getByText("Write", { exact: true })).toBeVisible();
  await expect(
    grants.getByRole("link", { name: "Manage access to library" }),
  ).toHaveAttribute(
    "href",
    `/org-crab/library/settings/access?repository_id=${repository}`,
  );
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth),
  ).toBeLessThanOrEqual(390);
  await expectNoAccessibilityViolations(page);
  await selectDarkTheme(page);
  await expectNoAccessibilityViolations(page);
  await page.getByRole("button", { name: "Invite to organization" }).click();
  const invite = page.getByRole("dialog", { name: "Invite a member" });
  await expect(invite.getByLabel("Username")).toHaveValue("bob");
  await invite.getByRole("button", { name: "Create invitation" }).click();
  await expect(
    page
      .getByRole("status")
      .filter({ hasText: "Invitation sent to the collaborator." }),
  ).toBeVisible();
  expect(state.invitation?.recipient).toBe(bob);

  state.role = "member";
  await page.goto(`${root}?tab=people`);
  await expect(
    page.getByRole("heading", { name: "Members", exact: true }),
  ).toBeVisible();
  await expect(
    page.getByRole("link", { name: "Outside collaborators" }),
  ).toHaveCount(0);
});

test("bulk collaborator removal refreshes stale plans and recovers a lost reply", async ({
  page,
}) => {
  await fixture(page);
  const rootApi = `/api/organizations/${id}/outside-collaborators`;
  const first = "a".repeat(64);
  const second = "b".repeat(64);
  const people = [
    { key: first, name: "Northwind", profile: null, repository_count: 1 },
    { key: second, name: "Vendor team", profile: null, repository_count: 2 },
  ];
  let version = 7;
  let writes = 0;
  await page.route(
    (url) => url.pathname === rootApi,
    (route) =>
      route.fulfill({ json: { items: people, next: null, revision: version } }),
  );
  const plan = () => ({
    organization_revision: 1,
    catalog_revision: version,
    collaborators: [first, second],
    confirmation: "fixture-confirmation",
  });
  let accepted: ReturnType<typeof plan> | undefined;
  await page.route(
    (url) => url.pathname === `${rootApi}/removal-preview`,
    (route) => {
      expect(route.request().postDataJSON()).toEqual({
        collaborators: [first, second],
      });
      return route.fulfill({
        json: {
          plan: plan(),
          impact: { collaborators: 2, repositories: 2, grants: 3 },
          repository_names: ["library", "private-tool"],
        },
      });
    },
  );
  await page.route(
    (url) => url.pathname === `${rootApi}/removals`,
    (route) => {
      const request = route.request();
      expect(request.method()).toBe("POST");
      expect(request.headers()["x-csrf-token"]).toBe("csrf");
      expect(request.postDataJSON()).toEqual(accepted ?? plan());
      writes += 1;
      version += 1;
      if (writes === 1)
        return route.fulfill({
          status: 409,
          json: {
            error: { code: "conflict", message: "Repository access changed." },
          },
        });
      if (!accepted) {
        accepted = request.postDataJSON();
        people.length = 0;
        return route.abort("failed");
      }
      return route.fulfill({
        json: { collaborators: 2, repositories: 2, grants: 3 },
      });
    },
  );
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(`${root}?tab=outside-collaborators`);
  const trigger = page.getByRole("button", {
    name: "Remove from all repositories",
  });
  const dialog = page.getByRole("dialog", {
    name: "Remove outside collaborators",
  });
  async function selectCollaborators() {
    await page.getByRole("checkbox", { name: "Select Northwind" }).check();
    await page.getByRole("checkbox", { name: "Select Vendor team" }).check();
    await trigger.click();
    await expect(dialog.getByText("Northwind")).toBeVisible();
    await expect(dialog.getByText("Vendor team")).toBeVisible();
  }
  await selectCollaborators();
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(dialog).toHaveCount(0);
  expect(writes).toBe(0);
  await trigger.click();
  await expectNoAccessibilityViolations(page);
  await dialog
    .getByRole("button", { name: "Remove outside collaborators" })
    .click();
  await expect(dialog.getByRole("alert")).toContainText(
    "Repository access changed.",
  );
  await dialog.getByRole("button", { name: "Reload collaborators" }).click();
  await expect(trigger).toHaveCount(0);
  await selectCollaborators();
  await dialog
    .getByRole("button", { name: "Remove outside collaborators" })
    .click();
  await expect(
    dialog.getByRole("button", { name: "Retry removal" }),
  ).toBeEnabled();
  await page.reload();
  await dialog.getByRole("button", { name: "Retry removal" }).click();
  await expect(
    page.getByRole("status").filter({
      hasText: "Removed 3 direct repository grants for 2 collaborators.",
    }),
  ).toBeVisible();
  await expect(page.getByText("No outside collaborators")).toBeVisible();
  expect(writes).toBe(3);
});

test("owners can review and convert multiple selected members", async ({
  page,
}) => {
  const state = await fixture(page);
  const profiles = [
    { id: bob, name: "Bob", handle: "bob" },
    {
      id: "01900000-0000-7000-8000-000000000013",
      name: "Casey",
      handle: "casey",
    },
  ];
  state.members.push(
    ...profiles.map((profile) => ({
      actor: profile.id,
      role: "member" as const,
      version: 3,
      profile,
    })),
  );
  const base = `/api/organizations/${id}`;
  let attempts = 0;
  await page.route(
    (url) => url.pathname === `${base}/members/conversion`,
    (route) => {
      expect(route.request().method()).toBe("POST");
      expect(route.request().headers()["x-csrf-token"]).toBe("csrf");
      expect(route.request().postDataJSON()).toEqual({
        members: profiles.map((profile) => ({
          actor: profile.id,
          version: 3 + attempts,
        })),
      });
      attempts += 1;
      if (attempts === 1) {
        for (const member of state.members) {
          if (member.actor !== alice) member.version = 4;
        }
        return route.fulfill({
          status: 409,
          json: { error: { code: "conflict", message: "Member changed" } },
        });
      }
      state.members = state.members.filter((member) => member.actor === alice);
      return route.fulfill({ json: { converted: profiles.length } });
    },
  );
  await page.route(
    (url) => url.pathname === `${base}/outside-collaborators`,
    (route) =>
      route.fulfill({
        json: {
          items:
            attempts === 2
              ? profiles.map((profile, index) => ({
                  key: String(index).repeat(64),
                  name: profile.name,
                  profile,
                  repository_count: 2,
                }))
              : [],
          next: null,
          revision: 2,
        },
      }),
  );
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(`${root}?tab=people`);
  const all = page.getByRole("checkbox", { name: "Select page" });
  const trigger = page.getByRole("button", {
    name: "2 selected",
    exact: true,
  });
  const dialog = page.getByRole("dialog", {
    name: "Convert to outside collaborators",
  });
  async function reviewSelection() {
    await all.check();
    await page.getByRole("checkbox", { name: "Select Alice" }).uncheck();
    await expect(all).toHaveAttribute("aria-checked", "mixed");
    await trigger.click();
    await page
      .getByRole("menuitem", { name: "Convert to outside collaborators" })
      .click();
    await expect(dialog).toContainText("team-derived repository roles");
    await expect(dialog.getByText("Bob", { exact: true })).toBeVisible();
    await expect(dialog.getByText("Casey", { exact: true })).toBeVisible();
    await expect(dialog.getByText("Alice", { exact: true })).toHaveCount(0);
  }
  await reviewSelection();
  await expectNoAccessibilityViolations(page);
  await dialog
    .getByRole("button", { name: "Convert to outside collaborators" })
    .click();
  await expect(dialog.getByRole("alert")).toContainText("Member changed");
  await dialog.getByRole("button", { name: "Reload members" }).click();
  await expect(trigger).toHaveCount(0);
  await reviewSelection();
  await dialog
    .getByRole("button", { name: "Convert to outside collaborators" })
    .click();
  await expect(
    page
      .getByRole("status")
      .filter({ hasText: "Converted 2 members to outside collaborators." }),
  ).toBeVisible();
  await expect(
    page.getByRole("link", { name: "Bob", exact: true }),
  ).toHaveCount(0);
  await expect(
    page.getByRole("link", { name: "Casey", exact: true }),
  ).toHaveCount(0);
  await page.getByRole("link", { name: "Outside collaborators" }).click();
  for (const profile of profiles) {
    await expect(
      page.getByRole("link", { name: profile.name, exact: true }),
    ).toBeVisible();
    await expect(
      page.getByRole("button", {
        name: `View repository access for ${profile.name}`,
      }),
    ).toHaveText("2 repositories");
  }
});

test("owners review and remove selected members from People", async ({
  page,
}) => {
  const state = await fixture(page);
  const profiles = [
    { id: bob, name: "Bob", handle: "bob" },
    {
      id: "01900000-0000-7000-8000-000000000013",
      name: "Casey",
      handle: "casey",
    },
  ];
  state.members.push(
    ...profiles.map((profile, index) => ({
      actor: profile.id,
      role: "member" as const,
      version: index + 2,
      profile,
    })),
  );
  let writes = 0;
  await page.route(
    (url) => url.pathname === `/api/organizations/${id}/members/removal`,
    (route) => {
      expect(route.request().method()).toBe("POST");
      expect(route.request().headers()["x-csrf-token"]).toBe("csrf");
      expect(route.request().postDataJSON()).toEqual({
        members: profiles.map((profile, index) => ({
          actor: profile.id,
          version: index + 2,
        })),
      });
      writes += 1;
      state.members = state.members.filter((member) => member.actor === alice);
      return route.fulfill({ json: { removed: 2 } });
    },
  );
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(`${root}?tab=people`);
  await page.getByRole("checkbox", { name: "Select Bob" }).check();
  await page.getByRole("checkbox", { name: "Select Casey" }).check();
  const trigger = page.getByRole("button", { name: "2 selected", exact: true });
  const remove = page.getByRole("menuitem", {
    name: "Remove from organization",
  });
  const dialog = page.getByRole("dialog", { name: "Remove from organization" });
  await trigger.press("Enter");
  await remove.press("Enter");
  await expect(dialog).toContainText(
    "personal private forks of organization repositories",
  );
  await expect(dialog.getByText("Bob", { exact: true })).toBeVisible();
  await expect(dialog.getByText("Casey", { exact: true })).toBeVisible();
  await expectNoAccessibilityViolations(page);
  await dialog.getByRole("button", { name: "Cancel", exact: true }).click();
  await expect(trigger).toBeFocused();
  expect(writes).toBe(0);
  await trigger.click();
  await remove.click();
  await dialog
    .getByRole("button", { name: "Remove members", exact: true })
    .click();
  await expect(
    page.getByRole("status").filter({ hasText: "Removed 2 members." }),
  ).toBeVisible();
  await expect(
    page.getByRole("checkbox", { name: "Select Alice" }),
  ).toBeVisible();
  for (const profile of profiles) {
    await expect(
      page.getByRole("checkbox", { name: `Select ${profile.name}` }),
    ).toHaveCount(0);
  }
  expect(writes).toBe(1);
});

test("owners invite by stable account, preserve a conflicted form, and cancel without granting membership", async ({
  page,
}) => {
  const state = await fixture(page);
  await page.goto(`${root}?tab=people`);
  await page
    .getByRole("button", { name: "Invite member", exact: true })
    .click();
  const dialog = page.getByRole("dialog");
  await dialog.getByLabel("Username", { exact: true }).fill("bob");
  await dialog.getByRole("button", { name: "Bob @bob", exact: true }).click();
  await expect(
    dialog.getByRole("button", { name: "Create invitation", exact: true }),
  ).toBeEnabled();
  await expectNoAccessibilityViolations(page);
  state.fail = true;
  await dialog
    .getByRole("button", { name: "Create invitation", exact: true })
    .click();
  await expect(dialog.getByRole("alert")).toContainText("invitation changed");
  await expect(dialog.getByLabel("Username", { exact: true })).toHaveValue(
    "bob",
  );
  state.fail = false;
  await dialog
    .getByRole("button", { name: "Reload current data", exact: true })
    .click();
  await dialog
    .getByRole("button", { name: "Create invitation", exact: true })
    .click();
  await expect(dialog).toHaveCount(0);
  await expect(page.getByRole("status")).toContainText("Invitation created.");
  await page.getByRole("link", { name: "Invitations", exact: true }).click();
  await expect(
    page.getByRole("link", { name: "People", exact: true }),
  ).toHaveAttribute("aria-current", "page");
  await expect(
    page.getByRole("button", { name: "Cancel invitation", exact: true }),
  ).toBeVisible();
  expect(state.writes.slice(0, 2)).toEqual([
    { version: 0, role: "member" },
    { version: 0, role: "member" },
  ]);
  expect(state.members).toHaveLength(1);
  await page
    .getByRole("button", { name: "Cancel invitation", exact: true })
    .click();
  await expect(
    page.getByText("No pending invitations.", { exact: true }),
  ).toBeVisible();
  expect(state.invitation?.state).toBe("cancelled");
  await page.goto(`${root}?tab=people`);
  await page.getByRole("button", { name: "Actions for Alice" }).click();
  await page.getByRole("menuitem", { name: "Leave organization…" }).click();
  await page
    .getByRole("button", { name: "Leave organization", exact: true })
    .click();
  await expect(page.getByRole("alert").last()).toContainText(
    "retain at least one owner",
  );
  expect(state.members).toHaveLength(1);
});

test("an invitee accepts through their own endpoint and reload shows the persisted decision", async ({
  page,
}) => {
  const state = await fixture(page);
  state.invitation = {
    recipient: bob,
    role: "member",
    version: 4,
    member_version: 0,
    state: "pending",
    created_at_ms: Date.now(),
    expires_at_ms: Date.now() + 7 * 86400000,
  };
  await page.goto(`${root}/invitation?powerbar=1`);
  await expect(
    page.getByRole("heading", {
      name: "Invitation to Crab engineering",
      exact: true,
    }),
  ).toBeVisible();
  await page
    .getByRole("button", { name: "Join organization", exact: true })
    .click();
  await expect(
    page.getByText("You accepted this invitation.", { exact: true }),
  ).toBeVisible();
  expect(state.writes).toEqual([{ version: 4, accept: true }]);
  await page.reload();
  await expect(
    page.getByRole("link", { name: "View organization", exact: true }),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Join organization", exact: true }),
  ).toHaveCount(0);
});

test("owners can choose to restore a former member's previous access", async ({
  page,
}) => {
  const state = await fixture(page);
  state.reinstatement = { role: "owner", version: 4 };
  await page.goto(`${root}?tab=people`);
  await page
    .getByRole("button", { name: "Invite member", exact: true })
    .click();
  const dialog = page.getByRole("dialog");
  await dialog.getByLabel("Username", { exact: true }).fill("bob");
  await dialog.getByRole("button", { name: "Bob @bob", exact: true }).click();
  await expect(
    dialog.getByRole("button", { name: "Invite and start fresh" }),
  ).toBeEnabled();
  await dialog.getByRole("combobox", { name: "Previous access" }).click();
  await page.getByRole("option", { name: "Restore previous access" }).click();
  await expect(
    dialog.getByText("Rejoin as an owner", { exact: false }),
  ).toBeVisible();
  await expect(
    dialog.getByRole("combobox", { name: "Organization role" }),
  ).toHaveCount(0);
  await dialog.getByRole("button", { name: "Invite and reinstate" }).click();
  await expect(page.getByRole("status")).toContainText("Invitation created.");
  expect(state.writes).toEqual([
    { version: 0, role: "owner", reinstate_version: 4 },
  ]);
  await page.goto(`${root}/invitation`);
  await expect(
    page.getByText(
      "Accepting restores your eligible team and repository access.",
    ),
  ).toBeVisible();
});

test("organization settings and read-only people remain accessible at mobile widths in both themes", async ({
  page,
}) => {
  const state = await fixture(page);
  await page.goto(`${root}?tab=settings`);
  await page
    .getByLabel("Organization display name", { exact: true })
    .fill("Crab research");
  state.organization = {
    ...state.organization,
    name: "Concurrent saved name",
    version: 2,
  };
  await page
    .getByRole("button", { name: "Update profile", exact: true })
    .click();
  await expect(
    page.getByText("Concurrent saved name", { exact: true }),
  ).toBeVisible();
  await expect(
    page.getByLabel("Organization display name", { exact: true }),
  ).toHaveValue("Crab research");
  await page
    .getByRole("button", {
      name: "Keep draft with current version",
      exact: true,
    })
    .click();
  await page
    .getByRole("button", { name: "Update profile", exact: true })
    .click();
  await expect(
    page.getByRole("status").filter({ hasText: /^Organization updated\.$/ }),
  ).toBeVisible();
  await page.reload();
  await expect(
    page.getByLabel("Organization display name", { exact: true }),
  ).toHaveValue("Crab research");
  await page.setViewportSize({ width: 390, height: 844 });
  await expectNoAccessibilityViolations(page);
  await selectDarkTheme(page);
  await page.setViewportSize({ width: 320, height: 844 });
  await page.getByRole("link", { name: "Member privileges" }).click();
  await expect(
    page.getByRole("heading", { name: "Member privileges" }),
  ).toBeVisible();
  expect(
    await page.evaluate(
      () => document.documentElement.scrollWidth <= innerWidth,
    ),
  ).toBe(true);
  await expectNoAccessibilityViolations(page);
  await page.getByRole("link", { name: "General", exact: true }).click();
  await page
    .getByLabel("Organization handle", { exact: true })
    .fill("crab-research");
  await page.getByLabel("Website", { exact: true }).fill("https://crab.build");
  await page.getByLabel("Email", { exact: true }).fill("ops@crab.build");
  await page.getByLabel("Location", { exact: true }).fill("San Francisco");
  await page
    .getByRole("button", { name: "Update profile", exact: true })
    .click();
  await expect(page).toHaveURL(/\/crab-research\?tab=settings$/);
  await page.getByRole("link", { name: "Overview", exact: true }).click();
  await expect(page.getByText("@crab-research")).toBeVisible();
  await expect(page.getByText("San Francisco")).toBeVisible();
  await expect(
    page.getByRole("link", { name: "crab.build", exact: true }),
  ).toBeVisible();
  await expect(
    page.getByRole("link", { name: "ops@crab.build", exact: true }),
  ).toBeVisible();
  await page.goto(`${root}?tab=settings`);
  state.role = "member";
  await page.reload();
  await expect(page.getByRole("alert")).toContainText(
    "This organization page is unavailable.",
  );
  await page.goto(`${root}?tab=people`);
  await expect(
    page.getByRole("link", { name: "Settings", exact: true }),
  ).toHaveCount(0);
  await page.getByRole("button", { name: "Actions for Alice" }).click();
  await expect(page.getByRole("menuitem")).toHaveText([
    "View membership sources",
    "Leave organization…",
  ]);
  await page.keyboard.press("Escape");
  await expect(
    page.getByRole("link", { name: "Alice", exact: true }),
  ).toBeVisible();
  expect(
    await page.evaluate(
      () => document.documentElement.scrollWidth <= innerWidth,
    ),
  ).toBe(true);
});

test("members leave from their own People row or from Your organizations", async ({
  page,
}) => {
  const state = await fixture(page);
  state.role = "member";
  state.members = [{ ...state.members[0], role: "member", version: 3 }];
  let member = true;
  const removals: unknown[] = [];
  await page.route(
    (url) => url.pathname === `/api/organizations/${id}/members/removal`,
    (route) => {
      removals.push(route.request().postDataJSON());
      member = false;
      return route.fulfill({ json: { removed: 1 } });
    },
  );
  await page.route(
    (url) => url.pathname === "/api/organizations",
    (route) =>
      route.fulfill({
        json: {
          items: member
            ? [
                {
                  kind: "member",
                  organization: state.organization,
                  actor: alice,
                  role: "member",
                  can_create: false,
                  can_create_private: false,
                  can_create_public: false,
                },
              ]
            : [],
          next: null,
        },
      }),
  );
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(`${root}?tab=people`);
  const actions = page.getByRole("button", { name: "Actions for Alice" });
  await actions.click();
  await page.getByRole("menuitem", { name: "Leave organization…" }).click();
  const dialog = page.getByRole("dialog", { name: "Leave Crab engineering?" });
  await expect(dialog).toContainText("private forks");
  await expectNoAccessibilityViolations(page);
  await dialog.getByRole("button", { name: "Cancel", exact: true }).click();
  await expect(actions).toBeFocused();
  expect(removals).toEqual([]);

  await page.goto("/-/organizations");
  await page
    .getByRole("button", { name: "Leave Crab engineering", exact: true })
    .click();
  await dialog
    .getByRole("button", { name: "Leave organization", exact: true })
    .click();
  await expect(
    page.getByRole("status").filter({ hasText: "You left Crab engineering." }),
  ).toBeVisible();
  await expect(
    page.getByRole("link", { name: "Crab engineering", exact: true }),
  ).toHaveCount(0);
  expect(removals).toEqual([{ members: [{ actor: alice, version: 3 }] }]);
});

test("a former member can inspect their old decision without current metadata or an access link", async ({
  page,
}) => {
  const state = await fixture(page);
  state.metadataVisible = false;
  state.invitation = {
    recipient: bob,
    role: "member",
    version: 2,
    member_version: 0,
    state: "accepted",
    created_at_ms: 1700000000000,
    expires_at_ms: 1700604800000,
  };
  await page.goto(`${root}/invitation`);
  await expect(
    page.getByRole("heading", { name: "Organization invitation", exact: true }),
  ).toBeVisible();
  await expect(
    page.getByText("You accepted this invitation.", { exact: true }),
  ).toBeVisible();
  await expect(
    page.getByRole("link", { name: "View organization", exact: true }),
  ).toHaveCount(0);
  await expect(page.getByText("Crab engineering", { exact: true })).toHaveCount(
    0,
  );
  expect(state.writes).toEqual([]);
});

test("organization creation alert button preserves contrast and no underline in light and dark themes", async ({
  page,
}) => {
  await fixture(page);
  await page.route("**/api/profile", (route) =>
    route.fulfill({ json: { profile: null } }),
  );
  await page.goto("/-/organizations/new");
  const cta = page.getByRole("link", { name: "Set up your public profile" });
  await expect(cta).toBeVisible();
  for (const theme of ["light", "dark"] as const) {
    if (theme === "dark") {
      await selectDarkTheme(page);
    }
    const rest = await cta.evaluate((el) => {
      const style = getComputedStyle(el);
      return {
        color: style.color,
        backgroundColor: style.backgroundColor,
        textDecorationLine: style.textDecorationLine,
      };
    });
    expect(rest.textDecorationLine).toBe("none");
    expect(rest.color).not.toBe(rest.backgroundColor);
    await cta.hover();
    const hovered = await cta.evaluate((el) => {
      const style = getComputedStyle(el);
      return {
        color: style.color,
        backgroundColor: style.backgroundColor,
        textDecorationLine: style.textDecorationLine,
      };
    });
    expect(hovered.textDecorationLine).toBe("none");
    expect(hovered.color).not.toBe(hovered.backgroundColor);
    await expectNoAccessibilityViolations(page);
  }
});

test("a 401 from deleted repositories or automation does not trigger an infinite refresh loop when the session stays active", async ({
  page,
}) => {
  const state = await fixture(page);
  state.organization = { ...state.organization, handle: "aaaa" };
  let sessionAuthenticated = true;
  let sessionCalls = 0;
  let orgCalls = 0;
  let deletedCalls = 0;
  let automationCalls = 0;
  let sessionCallsBeforeDeleted = 0;
  let sessionCallsBeforeAutomation = 0;
  await page.route("**/api/**", async (route) => {
    const request = route.request();
    const { pathname } = new URL(request.url());
    if (pathname === "/api/session") {
      sessionCalls += 1;
      return route.fulfill({
        json: sessionAuthenticated
          ? {
              authenticated: true,
              mode: "local",
              user: null,
              csrf: null,
              can_sign_up: false,
            }
          : {
              authenticated: false,
              mode: "oidc",
              user: null,
              csrf: null,
              can_sign_up: false,
            },
      });
    }
    if (
      pathname === "/api/organizations/by-handle/aaaa" ||
      pathname === `/api/organizations/${id}`
    ) {
      orgCalls += 1;
      return route.fallback();
    }
    if (pathname === `/api/organizations/${id}/deleted-repositories`) {
      deletedCalls += 1;
      if (deletedCalls === 1) sessionCallsBeforeDeleted = sessionCalls;
      return route.fulfill({
        status: 401,
        json: {
          error: {
            code: "session_required",
            message: "Sign in to use account features",
          },
        },
      });
    }
    if (pathname === `/api/organizations/${id}/automation`) {
      automationCalls += 1;
      if (automationCalls === 1) sessionCallsBeforeAutomation = sessionCalls;
      return route.fulfill({
        status: 401,
        json: {
          error: {
            code: "session_required",
            message: "Sign in to use account features",
          },
        },
      });
    }
    return route.fallback();
  });

  await page.goto("/aaaa?tab=deleted-repositories");
  await expect(page.getByRole("alert")).toContainText(
    "Sign in to use account features",
  );
  await page.waitForTimeout(300);
  expect(deletedCalls).toBe(1);
  expect(orgCalls).toBe(1);
  expect(sessionCalls - sessionCallsBeforeDeleted).toBe(1);

  await page.getByRole("link", { name: "Automation", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText(
    "Sign in to use account features",
  );
  await page.waitForTimeout(300);
  expect(automationCalls).toBe(1);
  expect(orgCalls).toBe(1);
  expect(sessionCalls - sessionCallsBeforeAutomation).toBe(1);

  sessionAuthenticated = false;
  await page.getByRole("button", { name: "Try again", exact: true }).click();
  await expect(
    page.getByRole("heading", { name: "Sign in to Crab" }),
  ).toBeVisible();
});

test("an owner inspects provider sources and explicitly retains a member manually", async ({
  page,
}) => {
  const state = await fixture(page);
  state.members.push({
    actor: bob,
    role: "member",
    version: 3,
    profile: { id: bob, name: "Bob", handle: "bob" },
  });
  const sources = {
    manual: false,
    removed_version: null,
    revision: 1,
    next: null,
    sources: [
      {
        team: "01900000-0000-7000-8000-000000000020",
        group: "01900000-0000-7000-8000-000000000021",
        generation: "01900000-0000-7000-8000-000000000022",
        enrollment: "enroll_members",
        effective: true,
      },
    ],
  };
  await page.route(
    (url) => url.pathname === `/api/organizations/${id}/members/${bob}/sources`,
    (route) => route.fulfill({ json: sources }),
  );
  let retained = 0;
  await page.route(
    (url) => url.pathname === `/api/organizations/${id}/members/${bob}`,
    (route) => {
      expect(route.request().method()).toBe("PUT");
      expect(route.request().postDataJSON()).toEqual({
        version: 3,
        role: "member",
      });
      sources.manual = true;
      sources.revision += 1;
      state.members[1].version += 1;
      retained += 1;
      return route.fulfill({ json: { member: state.members[1] } });
    },
  );
  await page.goto(`${root}?tab=people`);
  await page
    .getByRole("button", { name: "Actions for Bob", exact: true })
    .click();
  await page.getByRole("menuitem", { name: "View membership sources" }).click();
  const summary = page.getByRole("dialog", { name: "Membership sources" });
  await expect(summary).toContainText("no manual membership grant");
  await expect(summary).toContainText("Managed enrollment · Effective source");
  await summary
    .getByRole("button", { name: "Keep membership manually" })
    .click();
  const confirm = page.getByRole("dialog", {
    name: "Keep Bob as a manual member?",
  });
  await expect(confirm).toContainText(
    "independently of provider group enrollment",
  );
  await confirm
    .getByRole("button", { name: "Keep membership manually" })
    .click();
  await expect(confirm).toHaveCount(0);
  expect(retained).toBe(1);
  await page
    .getByRole("button", { name: "Actions for Bob", exact: true })
    .click();
  await page.getByRole("menuitem", { name: "View membership sources" }).click();
  await expect(summary).toContainText(
    "Manual membership retains this member independently",
  );
  await expect(
    summary.getByRole("button", { name: "Keep membership manually" }),
  ).toHaveCount(0);
  expect(sources.sources).toHaveLength(1);
});

test("owners search, configure and revoke an organization CI job", async ({
  page,
}) => {
  await fixture(page);
  const path = `/api/organizations/${id}/integrations`;
  let items: { id: string; name: string; label: string; provider: string }[] =
    [];
  await page.route(
    (url) => url.pathname === path || url.pathname.startsWith(path + "/"),
    (route) => {
      const request = route.request();
      if (new URL(request.url()).pathname === path + "/resources") {
        expect(request.postDataJSON()).toEqual({
          provider: "gitlab",
          secret: "fixture-token",
        });
        return route.fulfill({ json: [{ id: 17, name: "team/ci" }] });
      }
      if (request.method() === "GET")
        return route.fulfill({ json: { items, available: true } });
      if (request.method() === "DELETE") {
        expect(new URL(request.url()).pathname).toBe(path + "/" + items[0].id);
        items = [];
        return route.fulfill({ json: { disconnected: true } });
      }
      const body = request.postDataJSON();
      expect(body).toEqual({
        id: expect.any(String),
        name: "Linux checks",
        reviewer: null,
        configuration: {
          job: {
            provider: "gitlab",
            project_id: 17,
            branch: "main",
            commit: "b".repeat(40),
          },
          secret: "fixture-token",
        },
      });
      items = [
        {
          id: body.id,
          name: body.name,
          label: "Project 17 · main",
          provider: "gitlab",
        },
      ];
      return route.fulfill({ json: { ci_token: "fixture-ci" } });
    },
  );
  await page.goto(root + "?tab=settings");
  await page.getByRole("link", { name: "Integrations", exact: true }).click();
  const catalog = page.getByRole("region", { name: "Connector catalog" });
  await expect(catalog.getByRole("button")).toHaveCount(5);
  await expectNoAccessibilityViolations(page);
  await page.getByLabel("Search connectors").fill("gitlab");
  await expect(catalog.getByRole("button")).toHaveCount(1);
  await catalog.getByRole("button", { name: "Connect GitLab CI/CD" }).click();
  await page.getByRole("button", { name: "Set up manually" }).click();
  await page.getByLabel("Connection name").fill("Linux checks");
  await page.getByLabel("Control branch").fill("main");
  await page.getByLabel("Control commit SHA").fill("b".repeat(40));
  await page.getByLabel("GitLab API token").fill("fixture-token");
  await page.getByRole("button", { name: "Find GitLab projects" }).click();
  await chooseSelectOption(page.getByLabel("Select a project"), {
    label: "team/ci (#17)",
  });
  await expect(page.getByLabel("GitLab.com project ID")).toHaveValue("17");
  await page.getByRole("button", { name: "Save integration" }).click();
  await expect(page.getByLabel("Organization CI token")).toHaveValue(
    "fixture-ci",
  );
  await page.getByRole("button", { name: "Done", exact: true }).click();
  await page.reload();
  await expect(page.getByText("Linux checks")).toBeVisible();
  await expect(page.getByLabel("Organization CI token")).toHaveCount(0);
  await page.getByRole("button", { name: "Remove Linux checks" }).click();
  await page.getByRole("button", { name: "Remove connection" }).click();
  await expect(page.getByText("Linux checks")).toHaveCount(0);
});

test("Azure pipeline lookup errors preserve the setup form and allow retry", async ({
  page,
}) => {
  await fixture(page);
  const path = `/api/organizations/${id}/integrations`;
  await page.route(
    (url) => url.pathname === path,
    (route) => route.fulfill({ json: { available: true, items: [] } }),
  );
  await page.route(
    (url) => url.pathname === path + "/resources",
    (route) => {
      const input = route.request().postDataJSON();
      expect(input).toMatchObject({
        provider: "azure_pipelines",
        organization: "team",
        project: "product",
      });
      if (input.secret === "old-token")
        return route.fulfill({
          status: 400,
          json: { error: { message: "Check the project and token access." } },
        });
      return route.fulfill({ json: [{ id: 42, name: "Build" }] });
    },
  );
  await page.goto(root + "?tab=integrations");
  await page.getByRole("button", { name: "Connect Azure Pipelines" }).click();
  await page.getByRole("button", { name: "Set up manually" }).click();
  await page.getByLabel("Connection name").fill("Build");
  await page.getByLabel("Azure DevOps organization").fill("team");
  await page.getByLabel("Project slug or ID").fill("product");
  const credential = page.getByLabel("Azure DevOps personal access token");
  const find = page.getByRole("button", { name: "Find Azure pipelines" });
  await credential.fill("old-token");
  await find.click();
  await expect(
    page.getByText("Check the project and token access.", { exact: true }),
  ).toBeVisible();
  await credential.fill("replacement-token");
  await find.click();
  await chooseSelectOption(page.getByLabel("Select a pipeline"), {
    label: "Build (#42)",
  });
  await expect(page.getByLabel("YAML pipeline ID")).toHaveValue("42");
  await expect(page.getByLabel("Connection name")).toHaveValue("Build");
  await page.getByRole("button", { name: "Cancel", exact: true }).click();
  await selectDarkTheme(page);
  await expectNoAccessibilityViolations(page);
});

test("GitHub Actions setup preserves the multiline App key and numeric IDs", async ({
  page,
}) => {
  await fixture(page);
  const path = `/api/organizations/${id}/integrations`;
  const key = "fixture first line\nfixture second line";
  const commit = "a".repeat(40);
  await page.route(
    (url) => url.pathname === path,
    (route) => {
      if (route.request().method() === "GET")
        return route.fulfill({ json: { available: true, items: [] } });
      expect(route.request().postDataJSON().configuration).toEqual({
        job: {
          provider: "github_actions",
          repository: "team/control",
          repository_id: 11,
          workflow: 22,
          app_id: 33,
          installation: 44,
          branch: "main",
          commit,
        },
        secret: key,
      });
      return route.fulfill({ json: { ci_token: "fixture-ci" } });
    },
  );
  await page.goto(root + "?tab=integrations");
  await page.getByRole("button", { name: "Connect GitHub Actions" }).click();
  await page.getByRole("button", { name: "Set up manually" }).click();
  await page.getByLabel("Connection name").fill("Test PRs");
  await page.getByLabel("Control repository (owner/name)").fill("team/control");
  await page.getByLabel("Repository ID").fill("11");
  await page.getByLabel("Workflow ID").fill("22");
  await page.getByLabel("GitHub App ID").fill("33");
  await page.getByLabel("Installation ID").fill("44");
  await page.getByLabel("Control branch").fill("main");
  await page.getByLabel("Control commit SHA").fill(commit);
  await page.getByLabel("GitHub App private key (PEM)").fill(key + "\n");
  await page.getByRole("button", { name: "Save integration" }).click();
  await expect(page.getByLabel("Organization CI token")).toHaveValue(
    "fixture-ci",
  );
  await expect(page.getByLabel("GitHub App private key (PEM)")).toHaveCount(0);
});

test("an owner connects existing security results without issuing checkout credentials", async ({
  page,
}) => {
  await fixture(page);
  const path = `/api/organizations/${id}/integrations`;
  let saved = false;
  await page.route(
    (url) => url.pathname === path,
    (route) => {
      if (route.request().method() === "GET") {
        const items = saved
          ? [
              {
                id: "policy",
                name: "Release policy",
                label: "team/mirror · Policy · App 77",
                provider: "github_checks",
              },
            ]
          : [];
        return route.fulfill({
          json: { items, available: true, reviewers: ["clippy"] },
        });
      }
      expect(route.request().postDataJSON()).toMatchObject({
        reviewer: null,
        configuration: {
          job: {
            provider: "github_checks",
            repository: "team/mirror",
            app_id: 77,
            check_name: "Policy",
          },
          secret: "",
        },
      });
      saved = true;
      return route.fulfill({ json: { attached: true } });
    },
  );
  await page.goto(root + "?tab=integrations");
  await page.getByLabel("Search connectors").fill("security");
  await expect(
    page.getByRole("region", { name: "Result connectors" }).getByRole("button"),
  ).toHaveCount(2);
  await page.getByRole("button", { name: "Connect GitHub Checks" }).click();
  await page.getByRole("button", { name: "Set up manually" }).click();
  await expect(page.getByLabel("Advisory review")).toHaveCount(0);
  await page.getByLabel("Connection name").fill("Release policy");
  await page.getByLabel("GitHub repository (owner/name)").fill("team/mirror");
  await page.getByLabel("Publishing GitHub App ID").fill("77");
  await page.getByLabel("Exact check name").fill("Policy");
  await page.getByRole("button", { name: "Save integration" }).click();
  await expect(page.getByText("Release policy", { exact: true })).toBeVisible();
  await expect(page.getByLabel("Organization CI token")).toHaveCount(0);
});

test("an organization review step gets its own reporting token", async ({
  page,
}) => {
  await fixture(page);
  await page.route(
    (url) => url.pathname === `/api/organizations/${id}/integrations`,
    (route) => {
      if (route.request().method() === "GET")
        return route.fulfill({
          json: {
            items: [],
            available: true,
            reviewers: ["clippy", "reviewdog"],
          },
        });
      expect(route.request().postDataJSON().reviewer).toBe("clippy");
      return route.fulfill({
        json: { ci_token: "fixture-ci", review_token: "fixture-review" },
      });
    },
  );
  await page.goto(root + "?tab=integrations");
  await page.getByRole("button", { name: "Connect GitLab CI/CD" }).click();
  await page.getByRole("button", { name: "Set up manually" }).click();
  await page.getByLabel("Connection name").fill("Lint");
  await page.getByLabel("GitLab.com project ID").fill("17");
  await page.getByLabel("Control branch").fill("main");
  await page.getByLabel("Control commit SHA").fill("a".repeat(40));
  await page.getByLabel("GitLab API token").fill("fixture-token");
  await chooseSelectOption(page.getByLabel("Advisory review"), "clippy");
  await expect(
    page.getByText(/cargo clippy --message-format=json/),
  ).toBeVisible();
  await page.getByRole("button", { name: "Save integration" }).click();
  await expect(page.getByLabel("Organization CI token")).toHaveValue(
    "fixture-ci",
  );
  await expect(page.getByLabel("Organization review token")).toHaveValue(
    "fixture-review",
  );
  await page.getByRole("button", { name: "Done", exact: true }).click();
  await expect(page.getByLabel("Organization review token")).toHaveCount(0);
});

test("the coverage connector sends a numeric threshold and no reviewer", async ({
  page,
}) => {
  await fixture(page);
  const path = `/api/organizations/${id}/integrations`;
  await page.route(
    (url) => url.pathname === path,
    (route) =>
      route.fulfill({
        json:
          route.request().method() === "GET"
            ? { items: [], available: true, reviewers: ["reviewdog"] }
            : { attached: true },
      }),
  );
  await page.goto(root + "?tab=integrations");
  await page.getByRole("button", { name: "Connect Codecov" }).click();
  await page.getByLabel("Connection name").fill("Coverage");
  await page.getByLabel("GitHub repository (owner/name)").fill("team/source");
  const threshold = page.getByLabel("Minimum coverage (%)");
  await threshold.fill("101");
  await page.getByRole("button", { name: "Save integration" }).click();
  await expect(threshold).toBeFocused();
  await threshold.fill("82");
  const saved = page.waitForRequest(
    (request) =>
      new URL(request.url()).pathname === path && request.method() === "POST",
  );
  await page.getByRole("button", { name: "Save integration" }).click();
  expect((await saved).postDataJSON().configuration).toEqual({
    job: { provider: "codecov", repository: "team/source", minimum: 82 },
    secret: "",
  });
  await expect(
    page.getByRole("button", { name: "Connect Codecov" }),
  ).toBeVisible();
});

test("policy setup discovers the exact publisher and published check", async ({
  page,
}) => {
  await fixture(page);
  const path = `/api/organizations/${id}/integrations`;
  const sha = "d".repeat(40);
  await page.route(
    (url) => url.pathname === path + "/resources",
    (route) => {
      expect(route.request().postDataJSON()).toEqual({
        provider: "github_checks",
        github_app: "socket-security",
        repository: "team/mirror",
        sha,
        secret: "",
      });
      return route.fulfill({
        json: [
          { id: 42, name: "Build" },
          { id: 42, name: "Socket policy" },
        ],
      });
    },
  );
  let saved = false;
  await page.route(
    (url) => url.pathname === path,
    (route) => {
      if (route.request().method() === "GET")
        return route.fulfill({
          json: {
            items: saved
              ? [
                  {
                    id: "gate",
                    name: "Socket",
                    provider: "github_checks",
                    label: "team/mirror · Socket policy · App 42",
                  },
                ]
              : [],
            available: true,
            policies: [
              {
                name: "Socket",
                id: "socket",
                github_app: "socket-security",
                category: "Dependency policy",
              },
            ],
          },
        });
      expect(route.request().postDataJSON()).toMatchObject({
        name: "Socket",
        reviewer: null,
        configuration: {
          job: {
            provider: "github_checks",
            repository: "team/mirror",
            app_id: 42,
            github_app: "socket-security",
            check_name: "Socket policy",
          },
          secret: "",
        },
      });
      saved = true;
      return route.fulfill({ json: { attached: true } });
    },
  );
  await page.goto(root + "?tab=integrations");
  await page.getByLabel("Search connectors").fill("socket");
  await page.getByRole("button", { name: "Connect Socket policy" }).click();
  await page.getByRole("button", { name: "Set up manually" }).click();
  await page.getByLabel("GitHub repository (owner/name)").fill("team/mirror");
  await page.getByLabel("Sample commit SHA").fill(sha);
  await page.getByRole("button", { name: "Find published results" }).click();
  await chooseSelectOption(page.getByLabel("Select a published result"), {
    label: "Socket policy (#42)",
  });
  await expect(page.getByLabel("Publishing GitHub App ID")).toHaveValue("42");
  await expect(page.getByLabel("Exact check name")).toHaveValue(
    "Socket policy",
  );
  await page.getByRole("button", { name: "Save integration" }).click();
  await expect(
    page.getByText("GitHub Checks · team/mirror · Socket policy · App 42"),
  ).toBeVisible();
});

test("policy setup binds multiple required decisions to the chosen CI job", async ({
  page,
}) => {
  await fixture(page);
  const path = `/api/organizations/${id}/integrations`;
  await page.route(
    (url) => url.pathname === path,
    (route) => {
      if (route.request().method() === "GET")
        return route.fulfill({
          json: {
            available: true,
            items: [],
            policies: [
              { name: "Snyk", id: "snyk", category: "Code security" },
              { name: "Cosign", id: "cosign", category: "Artifact signatures" },
            ],
          },
        });
      expect(route.request().postDataJSON().configuration).toEqual({
        job: {
          provider: "gitlab",
          project_id: 32,
          branch: "main",
          commit: "b".repeat(40),
        },
        secret: "fixture-token",
        policies: ["snyk", "cosign"],
      });
      return route.fulfill({ json: { ci_token: "fixture-ci" } });
    },
  );
  await page.goto(root + "?tab=integrations");
  await page.getByRole("button", { name: "Connect Snyk policy" }).click();
  await chooseSelectOption(page.getByLabel("Result source"), "gitlab");
  await page.getByRole("button", { name: "Set up manually" }).click();
  await expect(page.getByRole("checkbox", { name: "Snyk" })).toBeChecked();
  await page.getByRole("checkbox", { name: "Cosign" }).check();
  await expect(page.locator("pre")).toContainText('"provider": "cosign"');
  await page.getByLabel("GitLab.com project ID").fill("32");
  await page.getByLabel("Control branch").fill("main");
  await page.getByLabel("Control commit SHA").fill("b".repeat(40));
  await page.getByLabel("GitLab API token").fill("fixture-token");
  await page.getByRole("button", { name: "Save integration" }).click();
  await expect(page.getByLabel("Organization CI token")).toHaveValue(
    "fixture-ci",
  );
});

test("direct SonarQube setup sends the selected endpoint and branch without a CI token", async ({
  page,
}) => {
  await fixture(page);
  const path = `/api/organizations/${id}/integrations`;
  let saved = false;
  await page.route(
    (url) => url.pathname === path,
    (route) => {
      if (route.request().method() === "GET")
        return route.fulfill({
          json: {
            available: true,
            items: saved
              ? [
                  {
                    id: "quality",
                    name: "Quality gate",
                    provider: "sonarqube",
                    label: "team:work · main",
                  },
                ]
              : [],
          },
        });
      expect(route.request().postDataJSON().configuration).toEqual({
        job: {
          provider: "sonarqube",
          endpoint: "https://quality.example.com/sonar",
          project: "team:work",
          branch: "main",
        },
        secret: "fixture-token",
      });
      saved = true;
      return route.fulfill({ json: { attached: true } });
    },
  );
  await page.goto(root + "?tab=integrations");
  await page
    .getByRole("button", { name: "Connect SonarQube Cloud & Server" })
    .click();
  await page.getByLabel("Connection name").fill("Quality gate");
  await expect(page.getByLabel("SonarQube base URL")).toHaveValue(
    "https://sonarcloud.io",
  );
  await page
    .getByLabel("SonarQube base URL")
    .fill("https://quality.example.com/sonar");
  await page.getByLabel("Project key").fill("team:work");
  await page.getByLabel("Analysis branch").fill("main");
  await page.getByLabel("SonarQube token").fill("fixture-token");
  await page.getByRole("button", { name: "Save integration" }).click();
  await expect(page.getByText("Quality gate", { exact: true })).toBeVisible();
  await expect(page.getByLabel("Organization CI token")).toHaveCount(0);
});

for (const example of [
  {
    name: "Vercel",
    provider: "vercel",
    token: "Vercel access token",
    account: ["Vercel team ID", "team_id", "team_web"],
    resource: "project",
    field: "project_id",
    id: "prj_web",
    environment: ["Deployment environment", "environment", "production"],
  },
  {
    name: "Netlify",
    provider: "netlify",
    token: "Netlify access token",
    resource: "site",
    field: "site_id",
    id: "site-web",
    environment: ["Deploy context", "context", "branch-deploy"],
  },
  {
    name: "Cloudflare Pages",
    provider: "cloudflare_pages",
    token: "Cloudflare API token",
    account: ["Cloudflare account ID", "account_id", "a".repeat(32)],
    resource: "project",
    field: "project",
    id: "web",
    environment: ["Deployment environment", "environment", "preview"],
  },
  {
    name: "Render",
    provider: "render",
    token: "Render API key",
    resource: "service",
    field: "service_id",
    id: "srv-web",
  },
]) {
  test(`deployment connector discovers and connects ${example.name} without CI credentials`, async ({
    page,
  }) => {
    await fixture(page);
    const path = `/api/organizations/${id}/integrations`;
    const { account, environment, provider, name, resource, field } = example;
    const secret = "fixture-deployment-token";
    const scope = account ? { [account[1]]: account[2] } : {};
    const job = {
      provider,
      ...scope,
      [field]: example.id,
      ...(environment ? { [environment[1]]: environment[2] } : {}),
    };
    let saved = false;
    await page.route(
      (url) => url.pathname === path + "/resources",
      (route) => {
        expect(route.request().postDataJSON()).toEqual({
          provider,
          secret,
          ...scope,
        });
        return route.fulfill({ json: [{ id: example.id, name: "web" }] });
      },
    );
    await page.route(
      (url) => url.pathname === path,
      (route) => {
        if (route.request().method() === "GET")
          return route.fulfill({
            json: {
              available: true,
              reviewers: ["clippy"],
              items: saved
                ? [
                    {
                      id: "deployment",
                      name: "Web deployment",
                      provider,
                      label: example.id,
                    },
                  ]
                : [],
            },
          });
        expect(route.request().postDataJSON()).toEqual({
          id: expect.any(String),
          name: "Web deployment",
          configuration: { job, secret },
          reviewer: null,
        });
        saved = true;
        return route.fulfill({ json: { attached: true } });
      },
    );
    await page.goto(root + "?tab=integrations");
    const catalog = page.getByRole("region", { name: "Deployment connectors" });
    await expect(catalog.getByRole("button")).toHaveCount(4);
    await page.getByLabel("Search connectors").fill(name);
    await catalog
      .getByRole("button", { name: `Connect ${name}`, exact: true })
      .click();
    if (provider !== "netlify")
      await page.getByRole("button", { name: "Set up manually" }).click();
    await page.getByLabel("Connection name").fill("Web deployment");
    if (account) await page.getByLabel(account[0]).fill(account[2]);
    if (environment)
      await chooseSelectOption(page.getByLabel(environment[0]), environment[2]);
    await page.getByLabel(example.token).fill(secret);
    await page
      .getByRole("button", { name: `Find ${name} ${resource}s` })
      .click();
    await chooseSelectOption(page.getByLabel(`Select a ${resource}`), {
      label: example.id === "web" ? "web" : `web (#${example.id})`,
    });
    await expect(page.getByLabel("Advisory review")).toHaveCount(0);
    await page.getByRole("button", { name: "Save integration" }).click();
    await expect(
      page.getByText("Web deployment", { exact: true }),
    ).toBeVisible();
    await expect(page.getByLabel("Organization CI token")).toHaveCount(0);
  });
}

test("owners verify, browse and rotate shared credentials without changing the target", async ({
  page,
}) => {
  await fixture(page);
  const path = `/api/organizations/${id}/integrations`;
  const job = {
    id: "01900000-0000-7000-8000-000000000077",
    name: "Docs",
    version: 0,
    provider: "netlify",
    label: "site-1 · production",
    authorization: "test-account",
  };
  const account = {
    id: job.authorization,
    kind: "token",
    provider: "netlify",
    name: "Docs",
    version: 0,
  };
  let tests = 0;
  await page.route(
    (url) => url.pathname.startsWith(path),
    (route) => {
      const request = route.request();
      if (request.method() === "GET")
        return route.fulfill({
          json: { available: true, accounts: [account], items: [job] },
        });
      if (request.url().endsWith("/connections")) {
        expect(request.postDataJSON()).toEqual({
          action: "rotate",
          id: account.id,
          expected: 0,
          secret: "fixture-replacement",
        });
        account.version++;
        job.version++;
        return route.fulfill({ json: { rotated: true } });
      }
      if (request.method() === "PUT") {
        expect(new URL(request.url()).pathname).toBe(path + "/" + job.id);
        expect(request.postDataJSON()).toEqual({
          expected: 0,
          name: "Docs production",
        });
        job.version++;
        job.name = "Docs production";
        return route.fulfill({ json: { updated: true } });
      }
      expect(new URL(request.url()).pathname).toBe(
        path + "/" + job.id + "/test",
      );
      expect(request.postDataJSON()).toEqual({ expected: 0 });
      tests++;
      if (tests === 1)
        return route.fulfill({
          status: 400,
          json: { error: { message: "Could not list sites." } },
        });
      return route.fulfill({
        json: {
          selected: "site-1",
          items: [
            { id: "site-1", name: "Public docs" },
            { id: "site-2", name: "Preview" },
          ],
        },
      });
    },
  );
  await page.goto(root + "?tab=integrations");
  await expect(page.getByRole("tab", { name: /Connected/ })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  await page.getByRole("button", { name: "Test Docs" }).click();
  await expect(page.getByText("Could not list sites.")).toBeVisible();
  await page.getByRole("button", { name: "Test again" }).click();
  await expect(page.getByText("Verified this session")).toBeVisible();
  await page.getByLabel("Filter resources").fill("site-2");
  await expect(page.getByText("Preview", { exact: true })).toBeVisible();
  await expect(page.getByText("Public docs")).toHaveCount(0);
  await page.getByRole("button", { name: "Close", exact: true }).click();
  await page.getByRole("button", { name: "Edit Docs" }).click();
  await page.getByLabel("Connection name").fill("Docs production");
  await expect(page.getByLabel("Replacement provider token")).toHaveCount(0);
  await page.getByRole("button", { name: "Save changes" }).click();
  await expect(
    page.getByText("Docs production", { exact: true }),
  ).toBeVisible();
  await expect(page.getByText("Not tested", { exact: true })).toBeVisible();
  await expect(page.getByText(/site-1 · production/)).toBeVisible();
  await page.getByRole("tab", { name: "Provider accounts" }).click();
  await expect(page.getByText("Used by Docs production")).toBeVisible();
  await page.getByRole("button", { name: "Rotate token" }).click();
  await page
    .getByLabel("Replacement provider token")
    .fill("fixture-replacement");
  await page.getByRole("button", { name: "Save replacement" }).click();
  await expect(page.getByText(/Token version 2/)).toBeVisible();
  await expectNoAccessibilityViolations(page);
});

test("Netlify OAuth authorization hands an opaque grant to discovery and setup", async ({
  page,
}) => {
  await fixture(page);
  const path = `/api/organizations/${id}/integrations`;
  let saved = false;
  await page.route(
    (url) => url.pathname.startsWith(path),
    (route) => {
      const request = route.request();
      if (request.method() === "GET")
        return route.fulfill({
          json: {
            available: true,
            items: saved
              ? [
                  {
                    id: "docs",
                    name: "Website",
                    version: 0,
                    provider: "netlify",
                    label: "web",
                  },
                ]
              : [],
          },
        });
      const body = request.postDataJSON();
      const suffix = new URL(request.url()).pathname.slice(path.length);
      if (suffix === "/netlify/oauth") {
        if (body.client_id === "client")
          return route.fulfill({
            json: { ticket: "test-ticket", state: "sealed-state" },
          });
        expect(body).toEqual({ state: "sealed-state" });
        return route.fulfill({ json: { grant: "netlify-grant:opaque" } });
      }
      if (suffix === "/resources") {
        expect(body).toEqual({
          provider: "netlify",
          secret: "netlify-grant:opaque",
        });
        return route.fulfill({ json: [{ id: "web", name: "Docs" }] });
      }
      expect(body.configuration).toEqual({
        job: { provider: "netlify", site_id: "web", context: "deploy-preview" },
        secret: "netlify-grant:opaque",
      });
      saved = true;
      return route.fulfill({ json: { attached: true } });
    },
  );
  await page.goto(root + "?tab=integrations");
  await page.getByRole("button", { name: "Connect Netlify" }).click();
  await page.getByLabel("Connection name").fill("Website");
  await page.getByRole("button", { name: "Authorize with Netlify" }).click();
  await expect(
    page.getByRole("button", { name: "Save integration" }),
  ).toBeDisabled();
  await page.getByLabel("Netlify OAuth client ID").fill("client");
  await page.getByRole("button", { name: "Start authorization" }).click();
  await expect(
    page.getByRole("link", { name: /Approve on Netlify/ }),
  ).toHaveAttribute(
    "href",
    "https://app.netlify.com/authorize?response_type=ticket&ticket=test-ticket",
  );
  await page.getByRole("button", { name: "Finish authorization" }).click();
  await page.getByRole("button", { name: "Find Netlify sites" }).click();
  await chooseSelectOption(page.getByLabel("Select a site"), {
    label: "Docs (#web)",
  });
  await page.getByRole("button", { name: "Save integration" }).click();
  await expect(page.getByText("Website", { exact: true })).toBeVisible();
});

for (const type of ["Actions", "policy", "Chromatic"]) {
  const actions = type === "Actions";
  const visual = type === "Chromatic";
  const publisher = visual ? "chromatic-com" : "socket-security";
  test(`guided GitHub ${type} setup returns to the owner and saves a selection without manual fields`, async ({
    page,
    context,
  }) => {
    await fixture(page);
    const path = `/api/organizations/${id}/integrations`;
    const provider = actions ? "github_actions" : "github_checks";
    const name = actions ? "CI" : visual ? "Chromatic" : "Socket";
    let saved = false;
    await context.route(
      "https://github.com/settings/apps/new?*",
      async (route) => {
        const req = route.request();
        const state = new URL(req.url()).searchParams.get("state");
        const form = new URLSearchParams(req.postData()!);
        const manifest = JSON.parse(form.get("manifest")!);
        expect(req.method()).toBe("POST");
        expect(manifest.public).toBe(false);
        expect(manifest.default_permissions).toEqual(
          actions
            ? { contents: "read", actions: "write" }
            : { contents: "read", checks: "read" },
        );
        expect(manifest.redirect_url).toBe(new URL("/", page.url()).href);
        return route.fulfill({
          status: 303,
          headers: {
            location: manifest.redirect_url + "?code=example&state=" + state,
          },
        });
      },
    );
    await page.route(
      (url) => url.pathname.startsWith(path),
      (route) => {
        const req = route.request();
        if (req.method() === "GET")
          return route.fulfill({
            json: {
              available: true,
              reviewers: ["clippy"],
              policies: [
                {
                  name: visual ? "Chromatic" : "Socket",
                  id: visual ? "chromatic" : "socket",
                  github_app: publisher,
                  category: visual ? "Visual testing" : "Dependency policy",
                },
              ],
              items: saved
                ? [
                    {
                      name,
                      provider,
                      id: "job",
                      version: 0,
                      label: "org/project",
                    },
                  ]
                : [],
            },
          });
        const data = req.postDataJSON();
        if (req.url().endsWith("/connections")) {
          expect(data).toEqual({ action: "connect", state: "sealed" });
          return route.fulfill({
            json: { state: "reference", slug: "crab-demo" },
          });
        }
        if (req.url().endsWith("/github/setup")) {
          if (data.step === "register") {
            expect(data).toEqual({
              step: "register",
              code: "example",
              provider,
            });
            return route.fulfill({
              json: { state: "sealed", slug: "crab-demo" },
            });
          }
          expect(data.state).toBe("reference");
          if (data.step === "repositories")
            return route.fulfill({
              json: {
                repositories: [
                  { id: 17, full_name: "org/project", default_branch: "main" },
                ],
              },
            });
          const feature = visual && data.sample_branch === "feature/ui";
          expect(data).toEqual({
            step: "choices",
            repository_id: 17,
            state: "reference",
            ...(actions ? {} : { github_app: publisher }),
            ...(feature && { sample_branch: "feature/ui" }),
          });
          return route.fulfill({
            json: {
              branches: actions ? [] : ["main", "feature/ui"],
              branch: feature ? "feature/ui" : "main",
              sha: (feature ? "c" : "b").repeat(40),
              choices: [
                {
                  id: 42,
                  name: "CI",
                  grant:
                    visual && !feature ? "old-selection" : "sealed-selection",
                },
              ],
            },
          });
        }
        expect(data).toEqual({
          id: expect.any(String),
          name,
          reviewer: null,
          setup_grant: "sealed-selection",
        });
        saved = true;
        return route.fulfill({
          json: actions ? { ci_token: "fixture-ci" } : { attached: true },
        });
      },
    );
    await page.goto(root + "?tab=integrations");
    await page
      .getByRole("button", {
        name: actions ? "Connect GitHub Actions" : `Connect ${name} policy`,
      })
      .click();
    await expect(page.getByLabel("GitHub App private key (PEM)")).toHaveCount(
      0,
    );
    await expect(
      page.getByRole("button", { name: "Save integration" }),
    ).toBeDisabled();
    await page.getByRole("button", { name: "Continue with GitHub" }).click();
    await expect(
      page.getByRole("link", { name: /Install on GitHub/ }),
    ).toHaveAttribute(
      "href",
      "https://github.com/apps/crab-demo/installations/new",
    );
    await page.getByRole("button", { name: "Load repositories" }).click();
    await chooseSelectOption(page.getByLabel("GitHub repository"), {
      label: "org/project",
    });
    await chooseSelectOption(
      page.getByLabel(actions ? "Workflow" : "Published check", {
        exact: true,
      }),
      { label: actions ? "CI (#42)" : "CI (App 42)" },
    );
    if (actions) await expect(page.getByLabel("Sample branch")).toHaveCount(0);
    if (visual) {
      await chooseSelectOption(page.getByLabel("Sample branch"), {
        label: "feature/ui",
      });
      await expect(
        page.getByRole("button", { name: "Save integration" }),
      ).toBeDisabled();
      await expect(
        page.getByText("c".repeat(40), { exact: true }),
      ).toBeVisible();
      await chooseSelectOption(
        page.getByLabel("Published check", { exact: true }),
        { label: "CI (App 42)" },
      );
    }
    await expect(page.getByLabel("Connection name")).toHaveValue(name);
    await page.getByRole("button", { name: "Save integration" }).click();
    await expect(page.getByText(name, { exact: true })).toBeVisible();
  });
}

for (const { provider, name, fields } of [
  {
    provider: "circleci",
    name: "CircleCI",
    fields: [
      ["sample_pipeline", "Sample pipeline"],
      ["workflow", "Workflow"],
    ],
  },
  {
    provider: "bitrise",
    name: "Bitrise",
    fields: [
      ["app", "App"],
      ["workflow", "Workflow"],
    ],
  },
  {
    provider: "gitlab",
    name: "GitLab CI/CD",
    fields: [
      ["project", "Project"],
      ["control_branch", "Protected control branch"],
    ],
  },
  {
    provider: "gitlab_status",
    name: "GitLab commit status",
    fields: [
      ["project", "Project"],
      ["sample_branch", "Sample branch"],
      ["status", "Published status"],
    ],
  },
  {
    provider: "azure_pipelines",
    name: "Azure Pipelines",
    fields: [
      ["project", "Project"],
      ["pipeline", "Control pipeline"],
      ["revision", "Control build"],
    ],
  },
  {
    provider: "buildkite",
    name: "Buildkite",
    fields: [
      ["organization", "Buildkite organization"],
      ["pipeline", "Control pipeline"],
      ["revision", "Control build"],
    ],
  },
  {
    provider: "vercel",
    name: "Vercel",
    fields: [
      ["team", "Vercel team"],
      ["project", "Project"],
    ],
  },
  {
    provider: "cloudflare_pages",
    name: "Cloudflare Pages",
    fields: [
      ["account", "Cloudflare account"],
      ["project", "Project"],
    ],
  },
  { provider: "render", name: "Render", fields: [["service", "Service"]] },
]) {
  test(
    "guided setup saves a selected " +
      name +
      " target without resending the token",
    async ({ page }) => {
      await fixture(page);
      const path = "/api/organizations/" + id + "/integrations";
      const deploy = provider === "vercel" || provider === "cloudflare_pages";
      const azure = provider === "azure_pipelines";
      const build = azure || provider === "buildkite" || provider === "gitlab";
      const secret = "fixture-access";
      let saved = false;
      await page.route(
        (url) => url.pathname.startsWith(path),
        (route) => {
          const request = route.request();
          if (request.method() === "GET")
            return route.fulfill({
              json: {
                available: true,
                items: saved
                  ? [
                      {
                        id: "connection",
                        name: "Docs",
                        provider,
                        label: "test",
                      },
                    ]
                  : [],
              },
            });
          const input = request.postDataJSON();
          if (new URL(request.url()).pathname === path + "/setup") {
            if (input.state === "empty")
              return route.fulfill({
                json: { kind: fields[fields.length - 1][0], items: [] },
              });
            const level = input.state ? Number(input.state) : 0;
            expect(input).toEqual(
              level
                ? { state: String(level) }
                : { provider, secret, ...(azure && { organization: "team" }) },
            );
            const [kind] = fields[level];
            const items =
              level + 1 === fields.length
                ? [
                    {
                      label: "Docs",
                      name: "Docs",
                      grant: "selected",
                      ...(deploy ? { production: "production" } : {}),
                    },
                  ]
                : [
                    { label: "Team", state: String(level + 1) },
                    { label: "Empty", state: "empty" },
                  ];
            return route.fulfill({ json: { kind, items } });
          }
          expect(input).toEqual({
            id: expect.any(String),
            name: "Docs",
            setup_grant: deploy ? "production" : "selected",
            reviewer: null,
          });
          saved = true;
          return route.fulfill({
            json: build ? { ci_token: "fixture-ci" } : { attached: true },
          });
        },
      );
      await page.goto(root + "?tab=integrations");
      const catalog =
        provider === "circleci" || provider === "bitrise"
          ? page.getByRole("region", { name: "Workflow result connectors" })
          : page;
      await catalog
        .getByRole("button", { name: "Connect " + name, exact: true })
        .click();
      const form = page.getByRole("form", { name: "Add integration" });
      const save = form.getByRole("button", { name: "Save integration" });
      await expect(save).toBeDisabled();
      await form.locator('input[type="password"]').fill(secret);
      const proceed = form.getByRole("button", {
        name: "Continue with " + name,
      });
      if (azure) {
        await proceed.click();
        const org = form.getByLabel("Azure DevOps organization");
        await expect(org).toBeFocused();
        await org.fill("team");
      }
      await proceed.click();
      await expect(form.locator('input[type="password"]')).toHaveCount(0);
      for (const [, label] of fields)
        await chooseSelectOption(form.getByLabel(label, { exact: true }), "0");
      await expect(form.getByLabel("Connection name")).toHaveValue("Docs");
      if (provider === "gitlab_status") {
        const branch = form.getByLabel("Sample branch", { exact: true });
        await chooseSelectOption(branch, "1");
        await expect(
          form.getByText(/No published statuses found/),
        ).toBeVisible();
        await expect(save).toBeDisabled();
        await expect(form.getByLabel("Connection name")).toHaveCount(0);
        await chooseSelectOption(branch, "0");
        await chooseSelectOption(
          form.getByLabel("Published status", { exact: true }),
          "0",
        );
      }
      if (deploy) {
        await chooseSelectOption(
          form.getByLabel(fields[0][1], { exact: true }),
          "1",
        );
        await expect(form.getByText(/No matching resources/)).toBeVisible();
        await expect(save).toBeDisabled();
        await expect(form.getByLabel("Deployment environment")).toHaveCount(0);
        for (const [, label] of fields)
          await chooseSelectOption(
            form.getByLabel(label, { exact: true }),
            "0",
          );
        await chooseSelectOption(
          form.getByLabel("Deployment environment"),
          "production",
        );
      }
      await save.click();
      await expect(form).toHaveCount(0);
      const connections = page.getByRole("region", {
        name: "Shared connections",
      });
      await expect(
        connections.getByText("Docs", { exact: true }),
      ).toBeVisible();
      await expect(page.getByLabel("Organization CI token")).toHaveCount(
        build ? 1 : 0,
      );
    },
  );
}

test("changing the credential after a rejected account lookup clears the old setup", async ({
  page,
}) => {
  await fixture(page);
  const path = "/api/organizations/" + id + "/integrations";
  await page.route(
    (url) => url.pathname.startsWith(path),
    (route) => {
      if (route.request().method() === "GET")
        return route.fulfill({ json: { available: true, items: [] } });
      expect(new URL(route.request().url()).pathname).toBe(path + "/setup");
      const input = route.request().postDataJSON();
      if (input.state === "expired")
        return route.fulfill({
          status: 400,
          json: {
            error: {
              message:
                "Provider authorization expired or changed. Connect again.",
            },
          },
        });
      if (input.state === "current")
        return route.fulfill({
          json: {
            kind: "project",
            items: [
              {
                label: "Docs",
                name: "Docs",
                grant: "preview",
                production: "production",
              },
            ],
          },
        });
      expect(input.provider).toBe("vercel");
      return route.fulfill({
        json: {
          kind: "team",
          items: [
            {
              label: "Web",
              state: input.secret === "first" ? "expired" : "current",
            },
          ],
        },
      });
    },
  );
  await page.goto(root + "?tab=integrations");
  await page.getByRole("button", { name: "Connect Vercel" }).click();
  const form = page.getByRole("form", { name: "Add integration" });
  const credential = form.getByLabel("Vercel access token");
  const start = form.getByRole("button", { name: "Continue with Vercel" });
  const save = form.getByRole("button", { name: "Save integration" });
  const reset = form.getByRole("button", { name: "Change credential" });
  await credential.fill("first");
  await start.click();
  await chooseSelectOption(form.getByLabel("Vercel team"), "0");
  await expect(page.getByText(/Provider authorization expired/)).toBeVisible();
  await expect(save).toBeDisabled();
  await reset.click();
  await expect(credential).toHaveValue("");
  await credential.fill("replacement");
  await start.click();
  await chooseSelectOption(form.getByLabel("Vercel team"), "0");
  await chooseSelectOption(form.getByLabel("Project", { exact: true }), "0");
  const name = form.getByLabel("Connection name");
  await name.fill("Docs deployment");
  await chooseSelectOption(
    form.getByLabel("Deployment environment"),
    "production",
  );
  await expect(name).toHaveValue("Docs deployment");
  await expect(save).toBeEnabled();
  await reset.click();
  await expect(save).toBeDisabled();
  await expect(name).toHaveCount(0);
  await expect(credential).toHaveValue("");
});

test("owners reuse the saved App and review all dependent jobs before disconnecting", async ({
  page,
}) => {
  await fixture(page);
  const path = `/api/organizations/${id}/integrations`;
  const account = {
    id: "app",
    kind: "github",
    app_id: 4,
    installation: 5,
    slug: "crab-test",
    account: "team",
    version: 0,
    actions: true,
    checks: true,
  };
  const jobs = [
    {
      name: "Checks",
      provider: "github_checks",
      id: "job",
      version: 0,
      label: "org/project",
      authorization: account.id,
    },
  ];
  let deleted = false;
  await page.route(
    (url) => url.pathname.startsWith(path),
    (route) => {
      const req = route.request();
      if (req.method() === "GET")
        return route.fulfill({
          json: {
            available: true,
            accounts: deleted ? [] : [account],
            items: deleted ? [] : jobs,
          },
        });
      const data = req.postDataJSON();
      if (req.url().endsWith("/connections")) {
        if (data.action === "rotate") {
          expect(data).toEqual({
            action: "rotate",
            id: "app",
            expected: 0,
            secret: "fixture",
          });
          account.version++;
          return route.fulfill({ json: { rotated: true } });
        }
        if (data.action === "revoke") {
          expect(data).toEqual({
            action: "revoke",
            id: "app",
            expected: 1,
            jobs: ["job", "job2"],
          });
          deleted = true;
          return route.fulfill({ json: { disconnected: true } });
        }
        expect(data).toEqual({
          action: "use",
          id: "app",
          expected: 0,
          provider: "github_actions",
        });
        return route.fulfill({
          json: { state: "reference", slug: account.slug },
        });
      }
      if (req.url().endsWith("/github/setup")) {
        expect(data.state).toBe("reference");
        if (data.step === "repositories")
          return route.fulfill({
            json: {
              repositories: [
                { id: 17, full_name: "org/project", default_branch: "main" },
              ],
            },
          });
        expect(data.step).toBe("choices");
        return route.fulfill({
          json: {
            branch: "main",
            branches: [],
            sha: "c".repeat(40),
            choices: [{ name: "Rust CI", id: 42, grant: "job-grant" }],
          },
        });
      }
      expect(data).toEqual({
        id: expect.any(String),
        name: "Rust CI",
        reviewer: null,
        setup_grant: "job-grant",
      });
      jobs.push({
        name: "Rust CI",
        provider: "github_actions",
        id: "job2",
        version: 0,
        label: "org/project",
        authorization: account.id,
      });
      return route.fulfill({ json: { ci_token: "fixture-ci" } });
    },
  );
  await page.goto(root + "?tab=integrations");
  const accounts = page.getByRole("tab", { name: "Provider accounts" });
  const button = (name: string) =>
    page.getByRole("button", { name, exact: true });
  await accounts.click();
  await button("Add workflow").click();
  await button("Use GitHub App").click();
  await chooseSelectOption(page.getByLabel("GitHub repository"), {
    label: "org/project",
  });
  await chooseSelectOption(page.getByLabel("Workflow", { exact: true }), {
    label: "Rust CI (#42)",
  });
  await button("Save integration").click();
  await button("Done").click();
  await accounts.click();
  await expect(page.getByText("Used by Checks, Rust CI")).toBeVisible();
  await button("Rotate key").click();
  await page.getByLabel(/New private key/).fill("fixture");
  await button("Verify and rotate").click();
  await expect(page.getByText(/Key version 2/)).toBeVisible();
  await button("Disconnect App").click();
  await expect(page.getByText(/all 2 listed integrations/)).toBeVisible();
  await button("Disconnect and remove integrations").click();
  await expect(page.getByText("No provider accounts yet.")).toBeVisible();
});

test("owners use a saved account for discovery and can switch to a new credential", async ({
  page,
}) => {
  await fixture(page);
  const path = "/api/organizations/" + id + "/integrations";
  const account = {
    id: "saved",
    kind: "token",
    name: "Team",
    version: 3,
    provider: "render",
  };
  let saved = false;
  await page.route(
    (url) => url.pathname.startsWith(path),
    (route) => {
      const req = route.request();
      if (req.method() === "GET")
        return route.fulfill({
          json: {
            available: true,
            accounts: [account],
            items: saved
              ? [
                  {
                    id: "job",
                    name: "Preview",
                    label: "service",
                    provider: "render",
                    authorization: account.id,
                    version: 0,
                  },
                ]
              : [],
          },
        });
      if (req.url().endsWith("/setup")) {
        expect(req.postDataJSON()).toEqual({
          provider: "render",
          secret: { id: "saved", version: 3 },
        });
        return route.fulfill({
          json: {
            kind: "service",
            items: [{ label: "Preview", name: "Preview", grant: "opaque" }],
          },
        });
      }
      expect(req.postDataJSON()).toEqual({
        id: expect.any(String),
        name: "Preview",
        reviewer: null,
        setup_grant: "opaque",
      });
      saved = true;
      return route.fulfill({ json: { attached: true } });
    },
  );
  await page.goto(root + "?tab=integrations");
  await page.getByRole("tab", { name: "Provider accounts" }).click();
  await page.getByRole("button", { name: "Add integration" }).click();
  const form = page.getByRole("form", { name: "Add integration" });
  const select = form.getByLabel("Provider account", { exact: true });
  const proceed = form.getByRole("button", { name: "Continue with Render" });
  await expect(form.locator('input[type="password"]')).toHaveCount(0);
  await proceed.click();
  await chooseSelectOption(form.getByLabel("Service", { exact: true }), "0");
  await chooseSelectOption(select, "new");
  await expect(form.getByLabel("Render API key")).toHaveValue("");
  await expect(
    form.getByRole("button", { name: "Save integration" }),
  ).toBeDisabled();
  await chooseSelectOption(select, "saved");
  await proceed.click();
  await chooseSelectOption(form.getByLabel("Service", { exact: true }), "0");
  await form.getByRole("button", { name: "Save integration" }).click();
  await expect(
    page.getByRole("button", { name: "Test Preview" }),
  ).toBeVisible();
});

test("a saved external connector keeps its authorized endpoint on the manual form", async ({
  page,
}) => {
  await fixture(page);
  const path = "/api/organizations/" + id + "/integrations";
  const endpoint = "https://runner.example.com/ci";
  const account = {
    id: "runner",
    kind: "token",
    name: "Runner",
    version: 1,
    provider: "external",
    endpoint,
  };
  await page.route(
    (url) => url.pathname === path,
    (route) =>
      route.fulfill({
        json: { available: true, accounts: [account], items: [] },
      }),
  );
  await page.goto(root + "?tab=integrations");
  await page.getByRole("tab", { name: "Provider accounts" }).click();
  await page.getByRole("button", { name: "Add integration" }).click();
  const url = page.getByLabel("Connector HTTPS endpoint");
  await expect(url).toHaveValue(endpoint);
  await expect(url).not.toBeEditable();
  await expect(page.getByLabel("Connector bearer token")).toHaveCount(0);
  await chooseSelectOption(
    page.getByLabel("Provider account", { exact: true }),
    "new",
  );
  await expect(url).toBeEditable();
  await expect(url).toHaveValue("");
  await expect(page.getByLabel("Connector bearer token")).toHaveValue("");
});

test("disabled registries stay out of organization navigation and requests", async ({
  page,
}) => {
  const state = await fixture(page);
  state.packagesEnabled = false;
  const requests: string[] = [];
  page.on("request", (request) => {
    if (request.url().includes("/package-registries"))
      requests.push(request.url());
  });
  await page.goto(root);
  await expect(
    page.getByRole("heading", { name: state.organization.name }),
  ).toBeVisible();
  await expect(page.getByRole("link", { name: /packages/i })).toHaveCount(0);
  await page.goto(root + "?tab=packages");
  await expect(
    page.getByText("Package registries are unavailable on this server."),
  ).toBeVisible();
  expect(requests).toEqual([]);
});

test("package directory pages by slug and only loads activity on demand", async ({
  page,
}) => {
  const state = await fixture(page);
  const owner = state.organization.handle;
  const registry = {
    id: "01900000-0000-7000-8000-000000000092",
    owner,
    slug: "team_python",
    display_name: "Team wheels",
    description: "Python packages",
    visibility: "private",
    ecosystem: "pypi",
  };
  const queries: string[] = [];
  await page.route("**/api/owners/*/package-registries?*", (route) => {
    const url = new URL(route.request().url());
    queries.push(url.search);
    const more =
      !url.searchParams.has("after") && !url.searchParams.has("prefix");
    const item = more
      ? { ...registry, slug: "first", display_name: "First registry" }
      : registry;
    return route.fulfill({
      json: {
        registries: [item],
        items: [],
        stats: {},
        next_slug: more ? "first" : null,
      },
    });
  });
  let activity = 0;
  await page.route("**/api/package-registries/*/usage", (route) => {
    activity++;
    return route.fulfill({
      json: {
        package_count: 1,
        version_count: 3,
        asset_count: 4,
        total_size_bytes: 12000,
        sample_items: [
          {
            name: "example",
            reference: "1.2.3",
            size_bytes: 5000,
            updated_at_ms: 1700000000000,
          },
        ],
      },
    });
  });
  await page.goto(`${root}?tab=packages`);
  await expect(
    page.getByRole("link", { name: "First registry" }),
  ).toBeVisible();
  expect(
    queries.every((query) => query === "?limit=12&include_usage=false"),
  ).toBeTruthy();
  expect(activity).toBe(0);
  await page.getByRole("button", { name: "Next", exact: true }).click();
  await expect(page.getByRole("link", { name: "Team wheels" })).toBeVisible();
  expect(queries.at(-1)).toContain("after=first");
  await page.getByRole("link", { name: "PyPI", exact: true }).click();
  await page
    .getByRole("searchbox", { name: "Filter by slug prefix" })
    .fill("TEAM_");
  await expect
    .poll(() => queries.at(-1))
    .toBe("?limit=12&include_usage=false&ecosystem=pypi&prefix=team_");
  await page.getByRole("button", { name: "Activity" }).click();
  await expect(page.getByRole("link", { name: "example" })).toHaveAttribute(
    "href",
    `/${owner}?tab=packages&ecosystem=pypi&registry=team_python&pkg=example&ver=1.2.3`,
  );
  await expectNoAccessibilityViolations(page);
  await page.setViewportSize({ width: 390, height: 844 });
  await selectDarkTheme(page);
  await expectNoAccessibilityViolations(page);
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth),
  ).toBeLessThanOrEqual(390);
});

test("package registry creation retries the same request and opens a private registry", async ({
  page,
}) => {
  const { organization } = await fixture(page);
  const record = {
    id: "01900000-0000-7000-8000-000000000093",
    owner: organization.handle,
    slug: "releases",
    ecosystem: "generic",
    display_name: "Releases",
    description: "",
    visibility: "private",
    policy_revision: 1,
    storage_generation: 1,
    retention: null,
  };
  const submissions: unknown[] = [];
  await page.route("**/api/owners/*/package-registries", (route) => {
    const request = route.request();
    expect(request.headers()["x-csrf-token"]).toBe("csrf");
    submissions.push(request.postDataJSON());
    if (submissions.length === 1)
      return route.fulfill({
        status: 503,
        json: { error: { message: "Please retry" } },
      });
    return route.fulfill({ status: 201, json: record });
  });
  await page.route("**/api/owners/*/package-registries/releases", (route) =>
    route.fulfill({ json: record }),
  );
  await page.route("**/api/package-registries/*/packages?*", (route) =>
    route.fulfill({ json: { packages: [], total: null, more: false } }),
  );
  await page.goto(`${root}?tab=packages&ecosystem=generic`);
  await page.getByRole("button", { name: "New registry" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByLabel("Display name").fill("Releases");
  await dialog
    .getByRole("button", { name: "Create Registry", exact: true })
    .click();
  await expect(dialog.getByRole("alert")).toHaveText("Please retry");
  await dialog
    .getByRole("button", { name: "Create Registry", exact: true })
    .click();
  await expect(
    page.getByText("Publish your first Generic package"),
  ).toBeVisible();
  expect(submissions).toEqual([
    expect.objectContaining({
      slug: "releases",
      ecosystem: "generic",
      visibility: "private",
      request_id: expect.any(String),
    }),
    submissions[0],
  ]);
});

test("registry members see setup without requesting owner credentials", async ({
  page,
}) => {
  const state = await fixture(page);
  state.role = "member";
  let tokenReads = 0;
  await page.route("**/api/owners/*/package-registries/tools", (route) =>
    route.fulfill({
      json: {
        id: "01900000-0000-7000-8000-000000000094",
        owner: state.organization.handle,
        slug: "tools",
        ecosystem: "generic",
        display_name: "Tools",
        visibility: "private",
        retention: null,
      },
    }),
  );
  await page.route("**/api/package-registries/*/packages?*", (route) =>
    route.fulfill({ json: { packages: [], total: null, more: false } }),
  );
  await page.route("**/api/package-registries/*/tokens**", (route) => {
    tokenReads++;
    return route.fulfill({ status: 403 });
  });
  await page.goto(`${root}?tab=packages&registry=tools&view=tokens`);
  await expect(
    page.getByText("Publish your first Generic package"),
  ).toBeVisible();
  await expect(
    page.getByRole("button", {
      name: /Access Tokens|Recently deleted|Upload Artifact/,
    }),
  ).toHaveCount(0);
  await page.getByRole("button", { name: "CLI & CI Setup" }).click();
  await expect(page.getByRole("dialog")).toBeVisible();
  await expect(page.getByRole("button", { name: "Manage Tokens" })).toHaveCount(
    0,
  );
  expect(tokenReads).toBe(0);
});

test("package recovery keeps a failed restore open and returns to the exact version on success", async ({
  page,
}) => {
  const { organization } = await fixture(page);
  const registry = {
    id: "01900000-0000-7000-8000-000000000095",
    owner: organization.handle,
    slug: "builds",
    ecosystem: "generic",
    display_name: "Builds",
    visibility: "private",
    retention: null,
  };
  await page.route("**/api/owners/*/package-registries/builds", (route) =>
    route.fulfill({ json: registry }),
  );
  await page.route("**/api/package-registries/*/deleted", (route) =>
    route.fulfill({
      json: {
        items: [
          {
            package: "tool",
            version: "1+test",
            deleted_at_ms: Date.now(),
            expires_at_ms: Date.now() + 30 * 86400000,
          },
        ],
        more: false,
      },
    }),
  );
  let attempts = 0;
  await page.route(
    "**/api/package-registries/*/packages/versions/restore?*",
    (route) => {
      expect(route.request().method()).toBe("POST");
      expect(new URL(route.request().url()).searchParams.get("version")).toBe(
        "1+test",
      );
      attempts++;
      return attempts === 1
        ? route.fulfill({
            status: 503,
            json: { error: { message: "Registry unavailable" } },
          })
        : route.fulfill({ json: { restored: true } });
    },
  );
  await page.goto(`${root}?tab=packages&registry=builds&view=deleted`);
  await page.getByRole("button", { name: "Restore", exact: true }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("Reassign tags separately");
  const submit = dialog.getByRole("button", { name: "Restore version" });
  await submit.click();
  await expect(dialog).toContainText("Registry unavailable");
  await submit.click();
  await expect(page).toHaveURL(
    (url) =>
      url.searchParams.get("pkg") === "tool" &&
      url.searchParams.get("ver") === "1+test",
  );
});

test("OCI versions load on demand and deleting the inspected tag retains its digest link", async ({
  page,
}) => {
  const { organization } = await fixture(page);
  const registry = {
    id: "01900000-0000-7000-8000-000000000096",
    owner: organization.handle,
    slug: "containers",
    ecosystem: "oci",
    display_name: "Team images",
    visibility: "private",
    retention: null,
  };
  const first = `sha256:${"a".repeat(64)}`;
  const second = `sha256:${"b".repeat(64)}`;
  let deleted = false;
  const manifest = (digest: string) => ({
    image: "service",
    digest,
    media_type: "application/vnd.oci.image.manifest.v1+json",
    created_at_ms: 1700000000000,
    deleted_at_ms: deleted && digest === second ? Date.now() : null,
  });
  const pages: (string | null)[] = [];
  await page.route("**/api/owners/*/package-registries/containers", (route) =>
    route.fulfill({ json: registry }),
  );
  await page.route("**/api/package-registries/*/inspect?*", (route) =>
    route.fulfill({
      json: {
        registry,
        manifest: manifest(second),
        target_manifest: manifest(second),
        config: null,
        layers: [],
        platforms: [],
        tags: [],
        referrers: [],
        tag_history: [],
        is_index: false,
        raw_manifest: {},
      },
    }),
  );
  await page.route("**/api/package-registries/*/versions?*", (route) => {
    const cursor = new URL(route.request().url()).searchParams.get("cursor");
    pages.push(cursor);
    return route.fulfill({
      json: {
        items: [
          { manifest: manifest(cursor ? second : first), tags: [], edges: [] },
        ],
        next_digest: cursor ? null : first,
      },
    });
  });
  await page.route("**/api/package-registries/*/versions/*?*", (route) => {
    expect(route.request().method()).toBe("DELETE");
    const url = new URL(route.request().url());
    expect(decodeURIComponent(url.pathname)).toBe(
      `/api/package-registries/${registry.id}/versions/${second}`,
    );
    expect(url.searchParams.get("image")).toBe("service");
    deleted = true;
    return route.fulfill({ status: 204 });
  });
  await page.goto(
    `${root}?tab=packages&registry=containers&image=service&ref=latest`,
  );
  const pull = page.getByRole("button", { name: "Copy pull" });
  await expect(pull).toBeVisible();
  expect(pages).toEqual([]);
  await page.getByRole("tab", { name: "Versions & Tags" }).click();
  await page.getByRole("button", { name: "Next", exact: true }).click();
  await page.getByRole("button", { name: `Delete manifest ${second}` }).click();
  expect(pages.at(-1)).toBe(first);
  expect(deleted).toBe(false);
  await page
    .getByRole("dialog")
    .getByRole("button", { name: "Delete version" })
    .click();
  await expect(page).toHaveURL((url) => url.searchParams.get("ref") === second);
  await expect(
    page.getByText(/hidden from pulls until restored/),
  ).toBeVisible();
  await expect(pull).toHaveCount(0);
});
