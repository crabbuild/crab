import { expect, test } from "@playwright/test";
import {
  expectNoAccessibilityViolations,
  selectDarkTheme,
} from "./accessibility";

test("home dashboard renders GitHub-style layout, filters, feed, drawer, and command search", async ({
  page,
}) => {
  const orgId = "01900000-0000-7000-8000-000000000010";
  const repoId = "00000000-0000-4000-8000-00000000000a";
  const now = Date.UTC(2026, 10, 25, 18, 0, 0);

  await page.route("**/api/**", (route) => {
    const { pathname, searchParams } = new URL(route.request().url());
    if (pathname === "/api/session") {
      return route.fulfill({
        json: {
          authenticated: true,
          mode: "oidc",
          csrf: "fixture-csrf",
          can_sign_up: false,
          user: {
            issuer: "https://example.test",
            subject: "forhappy",
            name: "Haiping Fu",
          },
        },
      });
    }
    if (pathname === "/api/profile") {
      return route.fulfill({
        json: {
          profile: {
            id: "01900000-0000-7000-8000-000000000001",
            handle: "forhappy",
            name: "Haiping Fu",
            version: 1,
            created_at_ms: now - 86_400_000,
            updated_at_ms: now - 3_600_000,
          },
        },
      });
    }
    if (pathname === "/api/notifications/unread") {
      return route.fulfill({ json: { unread: true } });
    }
    if (pathname === "/api/notifications") {
      return route.fulfill({
        json: {
          items: [
            {
              id: "notice-1",
              repository: { id: repoId, owner: "crabbuild", name: "crab" },
              title: "Review requested on cellar PR #192",
              href: "/crabbuild/crab/pull/192",
              sender: "Haoxincode",
              reason: "review_requested",
              read: false,
              saved: false,
              done: false,
              updated: {
                id: "notice-1-pos",
                created_at_ms: now - 1_200_000,
              },
            },
          ],
          next: null,
        },
      });
    }
    if (pathname === "/api/organizations") {
      return route.fulfill({
        json: {
          items: [
            {
              kind: "member",
              actor: "actor-1",
              role: "owner",
              can_create: true,
              can_create_private: true,
              can_create_public: true,
              organization: {
                id: orgId,
                handle: "crabbuild",
                name: "crabbuild",
                description: "Crab engineering",
                version: 1,
                created_at_ms: now - 86_400_000,
                updated_at_ms: now - 86_400_000,
              },
            },
          ],
          next: null,
        },
      });
    }
    if (pathname === "/api/repos") {
      const repos = [
        "compass",
        "crab",
        "prolly",
        "fern",
        "cellar",
        "crab-enterprise",
        "trail",
        "canopy",
        "cellule",
        "silo",
        "extra-repo",
      ].map((name, index) => ({
        id: `00000000-0000-4000-8000-${String(index + 1).padStart(12, "0")}`,
        owner: "crabbuild",
        name,
        description: `${name} repository`,
        visibility: "public",
        archived: false,
        fork: false,
        access: "write",
        can_admin: true,
        archive_version: 0,
        protection_version: 0,
        protected_branches: [],
      }));
      return route.fulfill({ json: { repositories: repos, next: null } });
    }
    if (pathname === "/api/discussion-search") {
      const kind = searchParams.get("kind");
      if (kind === "pull") {
        return route.fulfill({
          json: {
            items: [
              {
                repository: { id: repoId, owner: "crabbuild", name: "cellar" },
                kind: "pull",
                number: 192,
                title: "Release SQL query slots after physical completion",
                state: "open",
                draft: false,
                created_at: now - 7_200_000,
                updated_at: now - 1_320_000,
                sort_value: now - 1_320_000,
                comments: 13,
                author: {
                  name: "Haiping Fu",
                  profile: {
                    id: "01900000-0000-7000-8000-000000000001",
                    handle: "forhappy",
                    name: "Haiping Fu",
                  },
                },
              },
            ],
            next: null,
          },
        });
      }
      return route.fulfill({
        json: {
          items: [
            {
              repository: { id: repoId, owner: "crabbuild", name: "crab" },
              kind: "issue",
              number: 471,
              title: "Feature request: Official MCP server for Crab",
              state: "open",
              draft: false,
              created_at: now - 86_400_000,
              updated_at: now - 3_600_000,
              sort_value: now - 3_600_000,
              comments: 1,
              author: {
                name: "Haoxincode",
                profile: null,
              },
            },
          ],
          next: null,
        },
      });
    }
    if (pathname === "/api/personal-work") {
      return route.fulfill({
        json: {
          items: [
            {
              repository: { id: repoId, owner: "crabbuild", name: "crab" },
              kind: searchParams.get("kind") ?? "pull",
              number: 686,
              title: "chore: prepare v2.0.0-alpha.2",
              state: "open",
              draft: false,
              created_at: now - 172_800_000,
              updated_at: now - 172_800_000,
              sort_value: now - 172_800_000,
              comments: 0,
              author: {
                name: "forhappy",
                profile: null,
              },
            },
          ],
          next: null,
        },
      });
    }
    return route.fulfill({ status: 404, json: {} });
  });

  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto("/");

  // Header & Greeting
  await expect(page).toHaveTitle("Dashboard · Crab");
  await expect(page.getByRole("heading", { name: /forhappy!/ })).toBeVisible();

  // Simplified GitHub-style toolbar: no Git access, code theme, or standalone theme toggles
  const header = page.locator(".global-header");
  await expect(header.getByText("Git access", { exact: true })).toHaveCount(0);
  await expect(header.locator('[aria-label^="Code theme:"]')).toHaveCount(0);
  await expect(header.locator('[aria-label="Dark"]')).toHaveCount(0);
  const searchButton = header.getByRole("button", {
    name: "Search Crab",
    exact: true,
  });
  await expect(searchButton).toBeVisible();
  // Browsers serialize flex alignment differently. Check the rendered leading edge.
  const searchLayout = await searchButton.evaluate((el) => {
    const style = getComputedStyle(el);
    const { left, width } = el.getBoundingClientRect();
    return {
      contentLeft: left + el.clientLeft + parseFloat(style.paddingLeft),
      iconLeft: el.querySelector("svg")?.getBoundingClientRect().left,
      textAlign: style.textAlign,
      width,
    };
  });
  expect(searchLayout.iconLeft).toBeCloseTo(searchLayout.contentLeft, 1);
  expect(searchLayout.textAlign).toBe("left");
  expect(searchLayout.width).toBeLessThanOrEqual(220);

  // User profile button renders a full-bleed large SVG avatar and neutral dropdown links
  const userMenuButton = header.getByRole("button", {
    name: "Open user menu",
    exact: true,
  });
  const avatarBox = await userMenuButton.locator("svg").boundingBox();
  expect(avatarBox).not.toBeNull();
  expect(avatarBox!.width).toBeGreaterThanOrEqual(34);
  expect(avatarBox!.height).toBeGreaterThanOrEqual(34);

  await userMenuButton.click();
  const profileItem = page.getByRole("menuitem", {
    name: "Your profile",
    exact: true,
  });
  await expect(profileItem).toBeVisible();
  const bodyColor = await page
    .locator("body")
    .evaluate((el) => getComputedStyle(el).color);
  await expect(profileItem).toHaveCSS("color", bodyColor);
  await expectNoAccessibilityViolations(page);
  await page.keyboard.press("Escape");

  // Workspace search composer keeps a single outer focus boundary with no inner box
  const composerInput = page.getByLabel("Workspace search query");
  await composerInput.focus();
  expect(
    await composerInput.evaluate((el) => {
      const style = getComputedStyle(el);
      return {
        borderWidth: style.borderTopWidth,
        boxShadow: style.boxShadow,
        outlineStyle: style.outlineStyle,
      };
    }),
  ).toEqual({
    borderWidth: "0px",
    boxShadow: "none",
    outlineStyle: "none",
  });

  // Left sidebar: top repositories, Show more, and live filter
  const topRepos = page.getByRole("list", { name: "Top repositories" });
  await expect(topRepos.getByRole("listitem")).toHaveCount(10);
  await page.getByRole("button", { name: "Show more" }).click();
  await expect(topRepos.getByRole("listitem")).toHaveCount(11);
  await page.getByRole("button", { name: "Filter top repositories" }).click();
  await page.getByRole("searchbox", { name: "Find a repository" }).fill("silo");
  await expect(topRepos.getByRole("listitem")).toHaveCount(1);
  await expect(topRepos.getByText("crabbuild/silo")).toBeVisible();

  // Pull requests & Issues cards with author and comment count
  await expect(
    page.getByRole("link", {
      name: "Release SQL query slots after physical completion",
    }),
  ).toBeVisible();
  await expect(page.getByLabel("13 comments")).toBeVisible();
  await expect(
    page.getByRole("link", {
      name: "Feature request: Official MCP server for Crab",
    }),
  ).toBeVisible();

  // Filter Pull requests card to Created by me
  await page.getByRole("button", { name: "Filter pull requests" }).click();
  await page.getByRole("menuitem", { name: "Created by me" }).click();
  await expect(
    page.getByRole("link", { name: "chore: prepare v2.0.0-alpha.2" }),
  ).toBeVisible();

  // Right rail updates
  await expect(
    page.getByRole("heading", { name: "Latest updates" }),
  ).toBeVisible();
  await expect(
    page.getByRole("link", { name: "View notifications" }),
  ).toBeVisible();

  // Pin tip dismissal & Feed switch
  await page.getByRole("button", { name: "Got it" }).click();
  await expect(page.getByText("Pin your homepage")).toHaveCount(0);
  await page.getByRole("button", { name: "Feed", exact: true }).click();
  await expect(page).toHaveURL(/tab=feed/);
  await expect(page.getByRole("heading", { name: "Feed" })).toBeVisible();
  await page.getByRole("button", { name: "Home", exact: true }).click();

  // Global navigation drawer & '/' command palette
  await page.getByRole("button", { name: "Open navigation menu" }).click();
  await expect(
    page.getByRole("dialog", { name: "Global navigation" }),
  ).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(
    page.getByRole("dialog", { name: "Global navigation" }),
  ).toHaveCount(0);

  await page.keyboard.press("/");
  const paletteInput = page
    .getByRole("dialog")
    .getByRole("searchbox", { name: "Search Crab" });
  await expect(paletteInput).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(paletteInput).toHaveCount(0);

  // Accessibility in light + dark mode and mobile viewport
  await expectNoAccessibilityViolations(page);
  await page.setViewportSize({ width: 390, height: 844 });
  await expect(page.locator("#home-top-repositories-heading")).toBeVisible();
  const searchFormBox = await page
    .getByRole("search", { name: "Workspace quick search" })
    .boundingBox();
  const topReposBox = await page
    .getByRole("list", { name: "Top repositories" })
    .boundingBox();
  const pullsHeadingBox = await page
    .getByRole("heading", { name: "Pull requests" })
    .boundingBox();
  const searchInBox = await page
    .getByRole("button", { name: /Search in:/ })
    .boundingBox();
  const submitSearchBox = await page
    .getByRole("button", { name: "Run workspace search" })
    .boundingBox();
  expect(searchFormBox).not.toBeNull();
  expect(topReposBox).not.toBeNull();
  expect(pullsHeadingBox).not.toBeNull();
  expect(searchInBox).not.toBeNull();
  expect(submitSearchBox).not.toBeNull();
  expect(searchFormBox!.y + searchFormBox!.height).toBeLessThanOrEqual(
    topReposBox!.y,
  );
  expect(topReposBox!.y + topReposBox!.height).toBeLessThanOrEqual(
    pullsHeadingBox!.y,
  );
  expect(submitSearchBox!.x).toBeGreaterThanOrEqual(
    searchInBox!.x + searchInBox!.width,
  );
  expect(submitSearchBox!.x + submitSearchBox!.width).toBeLessThanOrEqual(
    searchFormBox!.x + searchFormBox!.width,
  );
  expect(
    searchFormBox!.x +
      searchFormBox!.width -
      (submitSearchBox!.x + submitSearchBox!.width),
  ).toBeLessThanOrEqual(24);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(
    390,
  );
  await expectNoAccessibilityViolations(page);
  await selectDarkTheme(page);
  await expectNoAccessibilityViolations(page);
});

test("Create new menu supports issues, repositories, organizations, and repository/organization projects", async ({
  page,
}) => {
  const orgId = "01900000-0000-7000-8000-000000000010";
  const writableRepoId = "00000000-0000-4000-8000-000000000001";
  const personalRepoId = "00000000-0000-4000-8000-000000000005";
  const readOnlyRepoId = "00000000-0000-4000-8000-000000000002";
  const archivedRepoId = "00000000-0000-4000-8000-000000000003";
  const publicReadOnlyRepoId = "00000000-0000-4000-8000-000000000004";
  const now = Date.UTC(2026, 10, 25, 18, 0, 0);

  const repos = [
    {
      id: personalRepoId,
      owner: "forhappy",
      name: "notes",
      description: "Personal scratchpad",
      visibility: "private",
      public_read_only: false,
      archived: false,
      fork: false,
      access: "write",
      can_admin: true,
      archive_version: 0,
      protection_version: 0,
      protected_branches: [],
    },
    {
      id: writableRepoId,
      owner: "crabbuild",
      name: "crab",
      organization_id: orgId,
      description: "Primary repository",
      visibility: "private",
      public_read_only: false,
      archived: false,
      fork: false,
      access: "write",
      can_admin: true,
      archive_version: 0,
      protection_version: 0,
      protected_branches: [],
    },
    {
      id: readOnlyRepoId,
      owner: "crabbuild",
      name: "readonly-repo",
      organization_id: orgId,
      description: "Read-only mirror",
      visibility: "private",
      public_read_only: false,
      archived: false,
      fork: false,
      access: "read",
      can_admin: false,
      archive_version: 0,
      protection_version: 0,
      protected_branches: [],
    },
    {
      id: archivedRepoId,
      owner: "crabbuild",
      name: "archived-repo",
      organization_id: orgId,
      description: "Archived repository",
      visibility: "private",
      public_read_only: false,
      archived: true,
      fork: false,
      access: "write",
      can_admin: true,
      archive_version: 0,
      protection_version: 0,
      protected_branches: [],
    },
    {
      id: publicReadOnlyRepoId,
      owner: "crabbuild",
      name: "public-ro",
      organization_id: orgId,
      description: "Public read-only repository",
      visibility: "public",
      public_read_only: true,
      archived: false,
      fork: false,
      access: "read",
      can_admin: false,
      archive_version: 0,
      protection_version: 0,
      protected_branches: [],
    },
  ];

  const issueLabel = {
    id: 1,
    name: "bug",
    color: "1d76db",
    description: "Confirmed defect",
    version: 1,
    created_at: now,
    updated_at: now,
  };
  const issueType = {
    id: "00000000-0000-4000-8000-000000000030",
    name: "Bug",
    color: "red",
    description: "A defect",
  };
  const issueWrites: Array<{
    request_id: string;
    title: string;
    body: string;
    metadata: {
      label_ids: number[];
      assignee_ids: string[];
      milestone: number | null;
    };
  }> = [];
  const issueTypeWrites: Array<{ expected_version: number; type_id: string }> =
    [];
  const createdIssues = new Map<
    number,
    {
      number: number;
      title: string;
      body: string;
      labels: (typeof issueLabel)[];
      issue_type: typeof issueType | null;
      issue_type_version: number;
    }
  >();

  const repoProjectCommands: Array<{
    command: { kind: string; id: string; name: string };
  }> = [];
  const orgProjectCommands: Array<{
    command: { kind: string; id: string; name: string };
  }> = [];
  const templateDefinition = {
    name: "Team planning",
    description: "",
    readme: "",
    statuses: ["Todo", "In progress", "Done"],
    fields: [],
    views: [
      {
        id: "view-1",
        name: "Board",
        layout: "board",
        query: "",
        status: null,
        hide_closed: false,
      },
    ],
    is_template: false,
  };
  let createdRepoProject: { id: string; name: string } | null = null;
  let createdOrgProject: { id: string; name: string } | null = null;

  await page.route("**/api/**", async (route) => {
    const request = route.request();
    const { pathname } = new URL(request.url());
    if (pathname === "/api/session") {
      return route.fulfill({
        json: {
          authenticated: true,
          mode: "oidc",
          csrf: "fixture-csrf",
          can_sign_up: false,
          user: {
            issuer: "https://example.test",
            subject: "forhappy",
            name: "Haiping Fu",
          },
        },
      });
    }
    if (pathname === "/api/profile") {
      return route.fulfill({
        json: {
          profile: {
            id: "01900000-0000-7000-8000-000000000001",
            handle: "forhappy",
            name: "Haiping Fu",
            version: 1,
            created_at_ms: now,
            updated_at_ms: now,
          },
        },
      });
    }
    if (pathname === "/api/notifications/unread") {
      return route.fulfill({ json: { unread: false } });
    }
    if (pathname === "/api/notifications") {
      return route.fulfill({ json: { items: [], next: null } });
    }
    if (
      pathname === "/api/discussion-search" ||
      pathname === "/api/personal-work"
    ) {
      return route.fulfill({ json: { items: [], next: null } });
    }
    if (pathname === "/api/repos") {
      return route.fulfill({ json: { repositories: repos, next: null } });
    }
    if (pathname === "/api/organizations") {
      return route.fulfill({
        json: {
          items: [
            {
              kind: "member",
              actor: "actor-1",
              role: "owner",
              can_create: true,
              can_create_private: true,
              can_create_public: true,
              organization: {
                id: orgId,
                handle: "crabbuild",
                name: "crabbuild",
                description: "Crab engineering",
                version: 1,
                created_at_ms: now,
                updated_at_ms: now,
              },
            },
          ],
          next: null,
        },
      });
    }
    if (pathname === `/api/organizations/${orgId}`) {
      return route.fulfill({
        json: {
          organization: {
            id: orgId,
            handle: "crabbuild",
            name: "crabbuild",
            description: "Crab engineering",
            version: 1,
            created_at_ms: now,
            updated_at_ms: now,
          },
          actor: "actor-1",
          role: "owner",
          can_create: true,
        },
      });
    }
    if (pathname === "/api/repos/crabbuild/crab/refs") {
      return route.fulfill({
        json: {
          head: { name: "refs/heads/main", oid: "0".repeat(40) },
          unborn_head: null,
          refs: [{ name: "refs/heads/main", oid: "0".repeat(40) }],
          generation: 1,
        },
      });
    }
    if (pathname === "/api/repos/crabbuild/crab/issue-templates") {
      return route.fulfill({ json: { templates: [], config: null } });
    }
    if (pathname === "/api/repos/crabbuild/crab/issues/creation-context") {
      return route.fulfill({
        json: { types: [], projects: [], can_manage_projects: true },
      });
    }
    if (pathname === "/api/repos/crabbuild/crab/labels") {
      return route.fulfill({
        json: { items: [issueLabel], can_manage: true },
      });
    }
    if (pathname === "/api/repos/crabbuild/crab/assignees") {
      return route.fulfill({
        json: {
          items: [
            {
              id: "00000000-0000-4000-8000-000000000001",
              name: "Haiping Fu",
              profile: null,
            },
          ],
          can_manage: true,
        },
      });
    }
    if (pathname === "/api/repos/crabbuild/crab/milestones") {
      return route.fulfill({ json: { items: [], can_manage: true } });
    }
    if (
      pathname === "/api/repos/crabbuild/crab/discussion-search/issue-types"
    ) {
      return route.fulfill({
        json: {
          items: [
            {
              id: issueType.id,
              title: issueType.name,
              description: issueType.description,
            },
          ],
          truncated: false,
        },
      });
    }
    if (
      pathname === "/api/repos/crabbuild/crab/issues" &&
      request.method() === "POST"
    ) {
      const input = request.postDataJSON() as (typeof issueWrites)[number];
      issueWrites.push(input);
      const number = issueWrites.length;
      const issue = {
        number,
        title: input.title,
        body: input.body,
        labels: input.metadata.label_ids.length ? [issueLabel] : [],
        issue_type: null,
        issue_type_version: 0,
      };
      createdIssues.set(number, issue);
      return route.fulfill({
        status: 201,
        json: {
          ...issue,
          id: `issue-${number}`,
          state: "open",
          state_reason: null,
          closed_at: null,
          created_at: now,
          updated_at: now,
          author: { name: "Haiping Fu", profile: null },
          assignees: [],
          milestone: null,
          locked: false,
          active_lock_reason: null,
          version: 1,
          can_label: true,
          can_assign: true,
          can_close: true,
        },
      });
    }
    const typeMatch =
      /^\/api\/repos\/crabbuild\/crab\/issues\/(\d+)\/type$/.exec(pathname);
    if (typeMatch && request.method() === "PUT") {
      const body = request.postDataJSON() as {
        expected_version: number;
        type_id: string;
      };
      issueTypeWrites.push(body);
      const entry = createdIssues.get(Number(typeMatch[1]));
      if (entry) {
        entry.issue_type = issueType;
        entry.issue_type_version = 1;
      }
      return route.fulfill({ json: { version: 1 } });
    }
    const issueDetailMatch =
      /^\/api\/repos\/crabbuild\/crab\/issues\/(\d+)$/.exec(pathname);
    if (issueDetailMatch && request.method() === "GET") {
      const entry = createdIssues.get(Number(issueDetailMatch[1]));
      if (!entry) return route.fulfill({ status: 404, json: {} });
      return route.fulfill({
        json: {
          ...entry,
          id: `issue-${entry.number}`,
          state: "open",
          state_reason: null,
          closed_at: null,
          created_at: now,
          updated_at: now,
          author: { name: "Haiping Fu", profile: null },
          assignees: [],
          milestone: null,
          locked: false,
          active_lock_reason: null,
          version: 1,
          can_label: true,
          can_assign: true,
          can_close: true,
          issue_types: [issueType],
        },
      });
    }
    if (
      /^\/api\/repos\/crabbuild\/crab\/issues\/\d+\/(comments|timeline|projects|hierarchy|references|reactions)$/.test(
        pathname,
      )
    ) {
      return route.fulfill({
        json: { items: [], next: null, parents: [], children: [], links: [] },
      });
    }
    if (pathname === "/api/repos/crabbuild/crab/projects/templates") {
      return route.fulfill({
        json: {
          items: [
            {
              id: "team-planning",
              description: "Plan work together",
              definition: templateDefinition,
            },
          ],
        },
      });
    }
    if (pathname === "/api/repos/crabbuild/crab/projects") {
      return route.fulfill({
        json: {
          items: createdRepoProject
            ? [
                {
                  id: createdRepoProject.id,
                  definition: {
                    ...templateDefinition,
                    name: createdRepoProject.name,
                  },
                  version: 1,
                  archived: false,
                  created_at: now,
                  updated_at: now,
                },
              ]
            : [],
          next: null,
          can_manage: true,
        },
      });
    }
    if (pathname === "/api/repos/crabbuild/crab/projects/commands") {
      const body = request.postDataJSON() as {
        command: { kind: string; id: string; name: string };
      };
      repoProjectCommands.push(body);
      createdRepoProject = { id: body.command.id, name: body.command.name };
      return route.fulfill({
        json: {
          outcome: "applied",
          project: body.command.id,
          version: 1,
        },
      });
    }
    if (
      createdRepoProject &&
      pathname === `/api/repos/crabbuild/crab/projects/${createdRepoProject.id}`
    ) {
      return route.fulfill({
        json: {
          project: {
            id: createdRepoProject.id,
            definition: {
              ...templateDefinition,
              name: createdRepoProject.name,
            },
            version: 1,
            archived: false,
            created_at: now,
            updated_at: now,
          },
          can_manage: true,
          issue_types: [],
        },
      });
    }
    if (
      createdRepoProject &&
      pathname ===
        `/api/repos/crabbuild/crab/projects/${createdRepoProject.id}/items`
    ) {
      return route.fulfill({
        json: {
          project: {
            id: createdRepoProject.id,
            definition: {
              ...templateDefinition,
              name: createdRepoProject.name,
            },
            version: 1,
            archived: false,
            created_at: now,
            updated_at: now,
          },
          revision: 1,
          items: [],
          next: null,
          counts: {},
          total: 0,
        },
      });
    }
    if (pathname === `/api/organizations/${orgId}/projects/context`) {
      return route.fulfill({ json: { name: "crabbuild", can_create: true } });
    }
    if (pathname === `/api/organizations/${orgId}/projects`) {
      return route.fulfill({
        json: { items: [], next: null, revision: 1, can_create: true },
      });
    }
    if (pathname === `/api/organizations/${orgId}/projects/commands`) {
      const body = request.postDataJSON() as {
        command: { kind: string; id: string; name: string };
      };
      orgProjectCommands.push(body);
      createdOrgProject = { id: body.command.id, name: body.command.name };
      return route.fulfill({
        json: {
          outcome: "applied",
          project: body.command.id,
          version: 1,
        },
      });
    }
    if (
      createdOrgProject &&
      pathname ===
        `/api/organizations/${orgId}/projects/${createdOrgProject.id}`
    ) {
      return route.fulfill({
        json: {
          project: {
            id: createdOrgProject.id,
            properties: { status: "planned", health: "on_track", lead: null },
            definition: {
              ...templateDefinition,
              name: createdOrgProject.name,
            },
            version: 1,
            archived: false,
            created_at: now,
            updated_at: now,
          },
          can_manage: true,
          can_admin: true,
          repositories: [],
          restricted_repositories: 0,
          lead: null,
          issue_types: [],
        },
      });
    }
    if (
      createdOrgProject &&
      pathname ===
        `/api/organizations/${orgId}/projects/${createdOrgProject.id}/items`
    ) {
      return route.fulfill({
        json: {
          can_manage: true,
          page: {
            project: {
              id: createdOrgProject.id,
              properties: { status: "planned", health: "on_track", lead: null },
              definition: {
                ...templateDefinition,
                name: createdOrgProject.name,
              },
              version: 1,
              archived: false,
              created_at: now,
              updated_at: now,
            },
            revision: 1,
            items: [],
            next: null,
            counts: {},
            total: 0,
          },
        },
      });
    }
    return route.fulfill({ json: {} });
  });

  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto("/");

  const createButton = page.getByRole("button", {
    name: "Create new",
    exact: true,
  });
  await createButton.click();

  const menu = page.getByRole("menu");
  await expect(menu.getByRole("menuitem")).toHaveText([
    "New issue",
    "New repository",
    "Import repository",
    "New organization",
    "New project",
  ]);
  await expect(
    menu.getByRole("menuitem", { name: "New repository", exact: true }),
  ).toHaveAttribute("href", "/-/repositories/new");
  await expect(
    menu.getByRole("menuitem", { name: "Import repository", exact: true }),
  ).toHaveAttribute("href", "/-/repositories/import");
  await expect(
    menu.getByRole("menuitem", { name: "New organization", exact: true }),
  ).toHaveAttribute("href", "/-/organizations/new");

  // 1. New issue chooser groups personal & org repositories, then opens Create issue modal
  await menu.getByRole("menuitem", { name: "New issue", exact: true }).click();
  const issueChooser = page.getByRole("dialog", { name: "New issue" });
  await expect(issueChooser).toBeVisible();
  await expect(issueChooser.getByText("crabbuild/archived-repo")).toHaveCount(
    0,
  );
  await expect(issueChooser.getByText("crabbuild/public-ro")).toHaveCount(0);
  await expect(
    issueChooser.getByRole("list", { name: "Your repositories" }),
  ).toContainText("forhappy / notes");
  await expect(
    issueChooser.getByRole("list", { name: "crabbuild" }),
  ).toContainText("crabbuild / crab");
  await expect(
    issueChooser.getByRole("list", { name: "crabbuild" }),
  ).toContainText("crabbuild / readonly-repo");

  const scopeGroup = issueChooser.getByRole("radiogroup", {
    name: "Repository ownership scope",
  });
  await expectNoAccessibilityViolations(page);
  await scopeGroup
    .getByRole("radio", { name: "Personal", exact: true })
    .click();
  await expect(
    issueChooser.getByRole("list", { name: "Your repositories" }),
  ).toBeVisible();
  await expect(
    issueChooser.getByRole("list", { name: "crabbuild" }),
  ).toHaveCount(0);
  await scopeGroup
    .getByRole("radio", { name: "Organizations", exact: true })
    .click();
  await expect(
    issueChooser.getByRole("list", { name: "crabbuild" }),
  ).toBeVisible();
  await expect(
    issueChooser.getByRole("list", { name: "Your repositories" }),
  ).toHaveCount(0);
  await scopeGroup.getByRole("radio", { name: "All", exact: true }).click();

  await issueChooser.getByLabel("Filter repositories").fill("crabbuild/crab");
  await issueChooser.getByRole("button", { name: /crabbuild \/ crab/ }).click();

  const issueModal = page.getByRole("dialog", {
    name: "Create new issue in crabbuild/crab",
  });
  await expect(issueModal).toBeVisible();
  await issueModal
    .getByRole("button", { name: "Change repository", exact: true })
    .click();
  await expect(issueChooser).toBeVisible();
  await issueChooser.getByRole("button", { name: /crabbuild \/ crab/ }).click();
  await expect(issueModal).toBeVisible();
  await expectNoAccessibilityViolations(page);

  await issueModal
    .getByRole("textbox", { name: /Add a title/ })
    .fill("First modal issue");
  await issueModal
    .getByRole("textbox", { name: "Add a description", exact: true })
    .fill("Created from the GitHub-style modal");
  await issueModal
    .getByRole("button", { name: "Choose labels", exact: true })
    .click();
  await page.getByRole("checkbox", { name: "bug", exact: true }).check();
  await page.getByRole("button", { name: "Done", exact: true }).click();
  await issueModal
    .getByRole("button", { name: "Choose issue type", exact: true })
    .click();
  await page.getByRole("radio", { name: "Bug", exact: true }).check();
  await page.getByRole("button", { name: "Done", exact: true }).click();

  await issueModal.getByLabel("Create more", { exact: true }).check();
  await issueModal.getByRole("button", { name: /^Create/ }).click();
  await expect(issueModal).toBeVisible();
  await expect(
    issueModal.getByText("Created #1: First modal issue"),
  ).toBeVisible();
  await expect(
    issueModal.getByRole("textbox", { name: /Add a title/ }),
  ).toHaveValue("");
  expect(issueWrites[0]).toMatchObject({
    title: "First modal issue",
    body: "Created from the GitHub-style modal",
    metadata: { label_ids: [1], assignee_ids: [], milestone: null },
  });
  expect(issueTypeWrites).toEqual([
    { expected_version: 0, type_id: issueType.id },
  ]);

  await issueModal.getByLabel("Create more", { exact: true }).uncheck();
  await issueModal
    .getByRole("textbox", { name: /Add a title/ })
    .fill("Second modal issue");
  await issueModal.getByRole("button", { name: /^Create/ }).click();
  await expect(issueModal).toHaveCount(0);
  await expect(page).toHaveURL("/crabbuild/crab/issues/2");
  expect(issueWrites[1].request_id).not.toBe(issueWrites[0].request_id);

  // 2. New project (Repository level)
  await page.goto("/");
  await createButton.click();
  await page
    .getByRole("menuitem", { name: "New project", exact: true })
    .click();
  const projectDialog = page.getByRole("dialog", { name: "New project" });
  await expect(projectDialog).toBeVisible();
  await expect(
    projectDialog.getByText("crabbuild / readonly-repo"),
  ).toHaveCount(0);
  await expect(
    projectDialog.getByText("crabbuild / archived-repo"),
  ).toHaveCount(0);
  await expectNoAccessibilityViolations(page);

  await projectDialog
    .getByRole("button", { name: /crabbuild \/ crab/ })
    .click();
  const createRepoProjectDialog = page.getByRole("dialog", {
    name: "Create a project",
  });
  await expect(createRepoProjectDialog).toBeVisible();
  await createRepoProjectDialog
    .getByLabel("Project name", { exact: true })
    .fill("Repo roadmap");
  await createRepoProjectDialog
    .getByRole("button", { name: "Create project", exact: true })
    .click();
  expect(repoProjectCommands).toHaveLength(1);
  expect(repoProjectCommands[0].command).toMatchObject({
    kind: "create",
    name: "Repo roadmap",
  });
  await expect(createRepoProjectDialog).toHaveCount(0);
  await expect(page).toHaveURL(
    `/crabbuild/crab/projects/${repoProjectCommands[0].command.id}`,
  );

  // 3. New project (Organization level)
  await page.goto("/");
  await createButton.click();
  await page
    .getByRole("menuitem", { name: "New project", exact: true })
    .click();
  await expect(projectDialog).toBeVisible();
  await projectDialog
    .getByRole("tab", { name: "Organization", exact: true })
    .click();
  await projectDialog.getByRole("button", { name: /crabbuild/ }).click();
  const createOrgProjectDialog = page.getByRole("dialog", {
    name: "New project",
  });
  await expect(createOrgProjectDialog).toBeVisible();
  await createOrgProjectDialog
    .getByLabel("Project name", { exact: true })
    .fill("Org initiative");
  await createOrgProjectDialog
    .getByRole("button", { name: "Create project", exact: true })
    .click();
  expect(orgProjectCommands).toHaveLength(1);
  expect(orgProjectCommands[0].command).toMatchObject({
    kind: "create",
    name: "Org initiative",
  });
  await expect(createOrgProjectDialog).toHaveCount(0);
  await expect(page).toHaveURL(
    `/-/organizations/${orgId}/projects/${orgProjectCommands[0].command.id}`,
  );
});

test("local onboarding offers the first repository and follows a real catalog entry", async ({
  page,
}) => {
  const repositories: { owner: string; name: string; id: string }[] = [];
  await page.route("**/api/**", (route) => {
    const { pathname } = new URL(route.request().url());
    if (pathname === "/api/session")
      return route.fulfill({
        json: { mode: "local", authenticated: true, user: null, csrf: null },
      });
    if (pathname === "/api/repos")
      return route.fulfill({ json: { repositories, next: null } });
    return route.fulfill({
      json: { items: [], next: null, profile: null, unread: false },
    });
  });
  await page.goto("/");
  const guide = page
    .locator("details")
    .filter({ hasText: "Try Crab Server locally" });
  await expect(
    guide.getByRole("link", { name: "Create a repository" }),
  ).toHaveAttribute("href", "/-/repositories/new");
  repositories.push({
    owner: "local",
    name: "lab",
    id: "01900000-0000-7000-8000-000000000001",
  });
  await page.reload();
  await expect(guide.getByRole("link", { name: "local/lab" })).toHaveAttribute(
    "href",
    "/local/lab",
  );
  await expect(
    guide.getByRole("link", { name: "pull request" }),
  ).toHaveAttribute("href", "/local/lab/pulls");
});

test("Playground preserves older walkthroughs and scopes answers to a replay", async ({
  page,
}) => {
  await page.setViewportSize({ width: 375, height: 812 });
  let owner = "crab";
  let field_guide = false;
  await page.route("**/-/playground.json", (route) =>
    route.fulfill({
      json: {
        owner,
        field_guide,
        project: field_guide ? "my-lab" : undefined,
        version: "local",
        started_at: 1,
        free_kib: 1,
        used_kib: 1,
      },
    }),
  );
  await page.route("**/api/**", (route) => {
    const { pathname } = new URL(route.request().url());
    if (pathname === "/api/session")
      return route.fulfill({
        json: { mode: "local", authenticated: true, user: null, csrf: null },
      });
    if (pathname === "/api/repos")
      return route.fulfill({
        json: {
          repositories: ["hello", "datasets", "models", "gallery"].map(
            (name) => ({ owner, name, id: owner + "-" + name }),
          ),
          next: null,
        },
      });
    return route.fulfill({
      json: {
        items: [],
        counts: { open: 0, closed: 0, merged: 0 },
        next: null,
        profile: null,
        unread: false,
      },
    });
  });
  await page.goto("/");
  const guide = page.getByRole("region", { name: "Crab Playground" });
  await expect(guide).toContainText("1 of 5 complete");
  await expect(guide.getByRole("tablist")).toHaveCount(0);
  await expect(
    guide.getByRole("link", { name: "Open survey" }),
  ).toHaveAttribute("href", /config=default/);

  await guide.getByText("Playground settings").click();
  await expect(guide).toContainText("Project unavailable");
  await expect(guide).not.toContainText("docker compose -p");
  field_guide = true;
  await page.reload();
  await guide.getByText("Playground settings").click();
  await expect(guide).toContainText("docker compose -p my-lab down");
  await expect(
    guide.getByRole("link", { name: "Open survey" }),
  ).toHaveAttribute("href", /config=survey/);
  await expect(guide).not.toContainText("crab-demo");
  const data = guide.getByRole("tab", { name: /Data ·/ });
  await data.click();
  const input = guide.getByRole("textbox", { name: /lack a temperature/ });
  await input.fill("80");
  await input.press("Enter");
  await expect(guide).toContainText("1 of 2 correct");
  await expectNoAccessibilityViolations(page);
  await expect
    .poll(() => guide.evaluate((el) => el.scrollWidth - el.clientWidth))
    .toBe(0);

  owner = "crab-replay";
  await page.reload();
  await expect(guide.getByRole("tab", { name: /Git ·/ })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  await data.click();
  await expect(guide).toContainText("0 of 2 correct");
  await expect(
    guide.getByRole("link", { name: "Inspect the chart" }),
  ).toHaveAttribute("href", "/crab-replay/gallery/blob/main/sightings.svg");
});

test("the dashboard opens with its header in view on a phone", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.route("**/api/**", (route) => {
    const { pathname } = new URL(route.request().url());
    return route.fulfill({
      json:
        pathname === "/api/session"
          ? {
              authenticated: true,
              mode: "oidc",
              csrf: "fixture-csrf",
              can_sign_up: false,
              user: {
                issuer: "https://example.test",
                subject: "alice",
                name: "Alice",
              },
            }
          : { profile: null, repositories: [], items: [], next: null },
    });
  });
  await page.goto("/");
  await expect(
    page.getByRole("heading", { level: 1, name: /Alice/ }),
  ).toBeVisible();
  expect(await page.evaluate(() => window.scrollY)).toBe(0);
});
