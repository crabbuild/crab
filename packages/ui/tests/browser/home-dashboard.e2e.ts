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
  expect(
    await searchButton.evaluate((el) => ({
      justifyContent: getComputedStyle(el).justifyContent,
      textAlign: getComputedStyle(el).textAlign,
      width: el.getBoundingClientRect().width,
    })),
  ).toMatchObject({
    justifyContent: "flex-start",
    textAlign: "left",
  });
  expect((await searchButton.boundingBox())!.width).toBeLessThanOrEqual(220);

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
  await selectDarkTheme(page);
  await expectNoAccessibilityViolations(page);
  await page.setViewportSize({ width: 390, height: 844 });
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(
    390,
  );
});

test("Create new menu supports issues, repositories, organizations, and repository/organization projects", async ({
  page,
}) => {
  const orgId = "01900000-0000-7000-8000-000000000010";
  const writableRepoId = "00000000-0000-4000-8000-000000000001";
  const readOnlyRepoId = "00000000-0000-4000-8000-000000000002";
  const archivedRepoId = "00000000-0000-4000-8000-000000000003";
  const publicReadOnlyRepoId = "00000000-0000-4000-8000-000000000004";
  const now = Date.UTC(2026, 10, 25, 18, 0, 0);

  const repos = [
    {
      id: writableRepoId,
      owner: "crabbuild",
      name: "crab",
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
      return route.fulfill({ json: { labels: [] } });
    }
    if (pathname === "/api/repos/crabbuild/crab/assignees") {
      return route.fulfill({ json: { assignees: [] } });
    }
    if (pathname === "/api/repos/crabbuild/crab/milestones") {
      return route.fulfill({ json: { milestones: [] } });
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
  ).toHaveAttribute("href", "/-/new");
  await expect(
    menu.getByRole("menuitem", { name: "Import repository", exact: true }),
  ).toHaveAttribute("href", "/-/repositories");
  await expect(
    menu.getByRole("menuitem", { name: "New organization", exact: true }),
  ).toHaveAttribute("href", "/-/organizations/new");

  // 1. New issue chooser filters out archived and public read-only repositories
  await menu.getByRole("menuitem", { name: "New issue", exact: true }).click();
  const issueDialog = page.getByRole("dialog", { name: "New issue" });
  await expect(issueDialog).toBeVisible();
  await expect(issueDialog.getByText("crabbuild/archived-repo")).toHaveCount(0);
  await expect(issueDialog.getByText("crabbuild/public-ro")).toHaveCount(0);
  await expect(issueDialog.getByText("crabbuild/readonly-repo")).toBeVisible();
  await issueDialog.getByLabel("Filter repositories").fill("crabbuild/crab");
  await issueDialog.getByRole("button", { name: /crabbuild\/crab/ }).click();
  await expect(page).toHaveURL("/crabbuild/crab/issues/new");
  await expect(issueDialog).toHaveCount(0);

  // 2. New project (Repository level)
  await page.goto("/");
  await createButton.click();
  await page
    .getByRole("menuitem", { name: "New project", exact: true })
    .click();
  const projectDialog = page.getByRole("dialog", { name: "New project" });
  await expect(projectDialog).toBeVisible();
  await expect(projectDialog.getByText("crabbuild/readonly-repo")).toHaveCount(
    0,
  );
  await expect(projectDialog.getByText("crabbuild/archived-repo")).toHaveCount(
    0,
  );
  await expectNoAccessibilityViolations(page);

  await projectDialog.getByRole("button", { name: /crabbuild\/crab/ }).click();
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
