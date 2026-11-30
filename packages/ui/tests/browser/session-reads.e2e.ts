import { expect, test } from "@playwright/test";
import { mockPullRequest } from "./pulls/fixture";
import { emptyReactions } from "./fixtures";

const first = "01900000-0000-7000-8000-000000000501";
const second = "01900000-0000-7000-8000-000000000502";
const oid = "a".repeat(40);
const secret = "First account private repository description";
const repo = {
  id: "00000000-0000-4000-8000-000000000099",
  owner: "team",
  name: "project",
  description: secret,
  visibility: "private",
  access: "write",
  can_admin: true,
  can_maintain: true,
  archived: false,
  archive_version: 0,
  protection_version: 0,
  protected_branches: [],
};
for (const delayed of ["catalog", "tree"] as const) {
  test(`${delayed} must not expose A private response after B session refresh`, async ({
    page,
  }, testInfo) => {
    await mockPullRequest(page);
    let account = first;
    const reads: Array<{ endpoint: string; account: string }> = [];
    let release: (() => Promise<void>) | undefined;
    await page.route("**/api/session", (route) =>
      route.fulfill({
        json: {
          authenticated: true,
          account,
          mode: "account",
          csrf: `fixture-${account}`,
          user: {
            issuer: "https://identity.test",
            subject: "same-subject",
            name: account === first ? "First account" : "Second account",
          },
        },
      }),
    );
    await page.route(
      (url) => url.pathname === "/api/repos",
      (route) => {
        reads.push({ endpoint: "catalog", account });
        if (delayed === "catalog" && account === first) {
          release = () => route.fulfill({ json: { repositories: [repo] } });
          return;
        }
        return route.fulfill({
          json: {
            repositories: account === first || delayed === "tree" ? [repo] : [],
          },
        });
      },
    );
    await page.route(
      (url) => url.pathname.endsWith("/tree"),
      (route) => {
        reads.push({ endpoint: "tree", account });
        const data = {
          commit: oid,
          generation: 1,
          directory_oid: "b".repeat(40),
          items:
            delayed === "tree"
              ? [
                  {
                    path: "A-private-filename.txt",
                    path_hex: "412d707269766174652d66696c656e616d652e747874",
                    kind: "Blob",
                    oid: "c".repeat(40),
                    mode: "100644",
                    size: 1,
                  },
                ]
              : [],
          next: null,
        };
        if (delayed === "tree" && account === first) {
          release = () => route.fulfill({ json: data });
          return;
        }
        if (account === second && delayed === "tree")
          return route.fulfill({
            status: 403,
            json: {
              error: { message: "Second account cannot read private tree" },
            },
          });
        return route.fulfill({ json: data });
      },
    );
    await page.route(
      (url) => url.pathname.endsWith("/tree-attribution"),
      (route) =>
        route.fulfill({
          json: {
            state: "ready",
            commit: oid,
            generation: 1,
            directory_oid: "b".repeat(40),
            items: [],
          },
        }),
    );
    await page.goto("/team/project");
    await expect.poll(() => !!release).toBe(true);
    account = second;
    await page.evaluate(() =>
      window.dispatchEvent(new Event("crab-session-expired")),
    );
    await expect(
      page.getByRole("button", { name: "Open user menu" }),
    ).toHaveAttribute("title", "Second account");
    await page.evaluate(
      () =>
        new Promise((resolve) =>
          requestAnimationFrame(() => requestAnimationFrame(resolve)),
        ),
    );
    await release!();
    await testInfo.attach("request-authorities", {
      body: JSON.stringify(reads),
      contentType: "application/json",
    });
    if (delayed === "catalog") {
      await expect(
        page.getByRole("heading", {
          name: "Repository not found",
          exact: true,
        }),
      ).toBeVisible();
      expect(
        reads.some(
          (read) => read.endpoint === "catalog" && read.account === second,
        ),
      ).toBe(true);
      await expect(page.getByText(secret, { exact: true })).toHaveCount(0);
    } else {
      await expect(
        page.getByText("Second account cannot read private tree", {
          exact: true,
        }),
      ).toBeVisible();
      await expect(
        page.getByText("A-private-filename.txt", { exact: true }),
      ).toHaveCount(0);
    }
  });
}

test("private issue response must not cross an authenticated account remount", async ({
  page,
}, testInfo) => {
  await mockPullRequest(page);
  let account = first;
  const reads: string[] = [];
  let release: (() => Promise<void>) | undefined;
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        account,
        mode: "account",
        csrf: `fixture-${account}`,
        user: {
          issuer: "https://identity.test",
          subject: "same-subject",
          name: account === first ? "First account" : "Second account",
        },
      },
    }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos",
    (route) =>
      route.fulfill({
        json: { repositories: account === first ? [repo] : [] },
      }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/issues/1",
    (route) => {
      reads.push(account);
      if (account === second)
        return route.fulfill({
          status: 403,
          json: {
            error: { message: "Second account cannot read private issue" },
          },
        });
      release = () =>
        route.fulfill({
          json: {
            number: 1,
            title: "First account private issue",
            body: "First account private issue body",
            version: 1,
            state: "open",
            state_reason: null,
            created_at: 1700000000000,
            updated_at: 1700000000000,
            closed_at: null,
            author: { name: "Alice", profile: null },
            labels: [],
            assignees: [],
            can_edit: false,
            can_close: false,
            can_assign: false,
            can_label: false,
            reactions: emptyReactions(),
          },
        });
    },
  );
  await page.goto("/team/project/issues/1");
  await expect.poll(() => !!release).toBe(true);
  account = second;
  await page.evaluate(() =>
    window.dispatchEvent(new Event("crab-session-expired")),
  );
  await expect(
    page.getByRole("button", { name: "Open user menu" }),
  ).toHaveAttribute("title", "Second account");
  await page.evaluate(
    () =>
      new Promise((resolve) =>
        requestAnimationFrame(() => requestAnimationFrame(resolve)),
      ),
  );
  await release!();
  await expect(
    page.getByRole("heading", { name: "Repository not found", exact: true }),
  ).toBeVisible();
  await testInfo.attach("issue-request-accounts", {
    body: JSON.stringify(reads),
    contentType: "application/json",
  });
  await expect(
    page.getByText("First account private issue body", { exact: true }),
  ).toHaveCount(0);
});

test("ungated My work response must not cross account remount", async ({
  page,
}, info) => {
  await mockPullRequest(page);
  let account = first;
  const reads: string[] = [];
  let release: (() => Promise<void>) | undefined;
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        account,
        mode: "account",
        csrf: `fixture-${account}`,
        user: {
          issuer: "https://identity.test",
          subject: "same-subject",
          name: account === first ? "First account" : "Second account",
        },
      },
    }),
  );
  await page.route(
    (url) => url.pathname === "/api/personal-work",
    (route) => {
      reads.push(account);
      if (account === second)
        return route.fulfill({
          status: 403,
          json: {
            error: { message: "Second account cannot read first work list" },
          },
        });
      release = () =>
        route.fulfill({
          json: {
            items: [
              {
                repository: { id: repo.id, owner: repo.owner, name: repo.name },
                kind: "pull",
                number: 7,
                title: "First account private work item",
                draft: false,
                state: "open",
                created_at: 1700000000000,
                updated_at: 1700000000000,
              },
            ],
            next: null,
          },
        });
    },
  );
  await page.goto("/-/work");
  await expect.poll(() => !!release).toBe(true);
  account = second;
  await page.evaluate(() =>
    window.dispatchEvent(new Event("crab-session-expired")),
  );
  await expect(
    page.getByRole("button", { name: "Open user menu" }),
  ).toHaveAttribute("title", "Second account");
  await page.evaluate(
    () =>
      new Promise((resolve) =>
        requestAnimationFrame(() => requestAnimationFrame(resolve)),
      ),
  );
  await release!();
  await expect(
    page.getByText("Second account cannot read first work list", {
      exact: true,
    }),
  ).toBeVisible();
  await info.attach("work-request-accounts", {
    body: JSON.stringify(reads),
    contentType: "application/json",
  });
  await expect(
    page.getByText("First account private work item", { exact: true }),
  ).toHaveCount(0);
});

test("same account new source session must hide previously authorized issue", async ({
  page,
}, info) => {
  await mockPullRequest(page);
  let changed = false;
  const reads: boolean[] = [];
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        account: first,
        mode: "account",
        csrf: changed ? "fixture-second-session" : "fixture-first-session",
        user: {
          issuer: changed ? "https://github.example" : "https://identity.test",
          subject: changed ? "4242" : "same-subject",
          name: changed ? "Second source" : "First source",
        },
      },
    }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos",
    (route) => route.fulfill({ json: { repositories: changed ? [] : [repo] } }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/issues/1",
    (route) => {
      reads.push(changed);
      if (changed)
        return route.fulfill({
          status: 403,
          json: {
            error: {
              message: "Current source session cannot read private issue",
            },
          },
        });
      return route.fulfill({
        json: {
          number: 1,
          title: "First source private issue",
          body: "First source group-only issue body",
          version: 1,
          state: "open",
          state_reason: null,
          created_at: 1700000000000,
          updated_at: 1700000000000,
          closed_at: null,
          author: { name: "Alice", profile: null },
          labels: [],
          assignees: [],
          can_edit: false,
          can_close: false,
          can_assign: false,
          can_label: false,
          reactions: emptyReactions(),
        },
      });
    },
  );
  await page.goto("/team/project/issues/1");
  await expect(
    page.getByText("First source group-only issue body", { exact: true }),
  ).toBeVisible();
  changed = true;
  await page.evaluate(() =>
    window.dispatchEvent(new Event("crab-session-expired")),
  );
  await expect(
    page.getByRole("button", { name: "Open user menu" }),
  ).toHaveAttribute("title", "Second source");
  await expect(
    page.getByRole("heading", { name: "Repository not found", exact: true }),
  ).toBeVisible();
  await info.attach("source-session-reads", {
    body: JSON.stringify(reads),
    contentType: "application/json",
  });
  await expect(
    page.getByText("First source group-only issue body", { exact: true }),
  ).toHaveCount(0);
});

test("already-loaded catalog metadata is discarded before a different account can reuse it", async ({
  page,
}) => {
  await mockPullRequest(page);
  let account = first;
  const reads: string[] = [];
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        account,
        mode: "account",
        csrf: `fixture-${account}`,
        user: {
          issuer: "https://identity.test",
          subject: "same-subject",
          name: account === first ? "First account" : "Second account",
        },
      },
    }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos",
    (route) => {
      reads.push(account);
      return route.fulfill({
        json: { repositories: account === first ? [repo] : [] },
      });
    },
  );
  await page.route(
    (url) => url.pathname.endsWith("/tree"),
    (route) =>
      route.fulfill({
        json: {
          commit: oid,
          generation: 1,
          directory_oid: "b".repeat(40),
          items: [],
          next: null,
        },
      }),
  );
  await page.goto("/team/project");
  await expect(page.getByText(secret, { exact: true })).toBeVisible();
  account = second;
  await page.evaluate(() =>
    window.dispatchEvent(new Event("crab-session-expired")),
  );
  await expect(
    page.getByRole("button", { name: "Open user menu" }),
  ).toHaveAttribute("title", "Second account");
  await expect(
    page.getByRole("heading", { name: "Repository not found", exact: true }),
  ).toBeVisible();
  expect([...new Set(reads)]).toEqual([first, second]);
  await expect(page.getByText(secret, { exact: true })).toHaveCount(0);
});

for (const delayed of [false, true]) {
  test(`${delayed ? "pending" : "loaded"} organization ownership cannot cross account scope`, async ({
    page,
  }) => {
    await mockPullRequest(page);
    const organization = "01900000-0000-7000-8000-000000000510";
    let account = first;
    let release: (() => Promise<void>) | undefined;
    const reads: string[] = [];
    await page.route("**/api/session", (route) =>
      route.fulfill({
        json: {
          authenticated: true,
          account,
          mode: "account",
          csrf: `fixture-${account}`,
          user: {
            issuer: "https://identity.test",
            subject: "same-subject",
            name: account === first ? "First account" : "Second account",
          },
        },
      }),
    );
    await page.route(
      (url) => url.pathname === `/api/organizations/${organization}`,
      (route) => {
        reads.push(account);
        if (account === second)
          return route.fulfill({
            status: 404,
            json: {
              error: { message: "Current account cannot view organization" },
            },
          });
        const json = {
          organization: {
            id: organization,
            name: "First private organization",
            handle: "private-org",
            description: "",
            version: 1,
          },
          role: "owner",
          actor: first,
          can_create: true,
        };
        if (delayed) {
          release = () => route.fulfill({ json });
          return;
        }
        return route.fulfill({ json });
      },
    );
    await page.goto(`/-/organizations/${organization}?tab=settings`);
    if (delayed) await expect.poll(() => !!release).toBe(true);
    else
      await expect(
        page
          .getByRole("navigation", { name: "Organization", exact: true })
          .getByRole("link", { name: "Settings", exact: true }),
      ).toBeVisible();
    account = second;
    await page.evaluate(() =>
      window.dispatchEvent(new Event("crab-session-expired")),
    );
    await expect(
      page.getByRole("button", { name: "Open user menu" }),
    ).toHaveAttribute("title", "Second account");
    if (release) await release();
    await expect(
      page.getByText("Current account cannot view organization", {
        exact: true,
      }),
    ).toBeVisible();
    expect([...new Set(reads)]).toEqual([first, second]);
    await expect(
      page.getByRole("navigation", { name: "Organization", exact: true }),
    ).toHaveCount(0);
    await expect(
      page.getByText("First private organization", { exact: true }),
    ).toHaveCount(0);
  });
}
