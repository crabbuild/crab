import { expect, test, type Page } from "@playwright/test";
import { expectNoAccessibilityViolations, selectTheme } from "./accessibility";

const owner = "alice";

async function session(page: Page) {
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        csrf: "fixture-csrf",
        user: {
          issuer: "https://accounts.example",
          name: "Alice",
          subject: "alice",
        },
      },
    }),
  );
}

test("the owner picker scopes creation and import to the selected organization", async ({
  page,
}) => {
  await session(page);
  const id = "01900000-0000-7000-8000-000000000010";
  await page.route("**/api/organizations", (route) =>
    route.fulfill({
      json: {
        next: null,
        items: [
          {
            kind: "member",
            actor: "actor-id",
            role: "owner",
            can_create: true,
            organization: {
              id,
              handle: `org-${id.replaceAll("-", "")}`,
              name: "Crab engineering",
              description: "",
            },
          },
        ],
      },
    }),
  );
  await page.route(
    `**/api/organizations/${id}/repositories/creation`,
    (route) =>
      route.fulfill({
        json: {
          owner: `org-${id.replaceAll("-", "")}`,
          default_branch: "main",
          visibilities: ["public"],
        },
      }),
  );
  await page.route("**/api/repos/creation", (route) =>
    route.fulfill({
      json: {
        owner,
        default_branch: "main",
        visibilities: ["private", "public"],
      },
    }),
  );
  await page.route("**/api/repos?*", (route) =>
    route.fulfill({ json: { repositories: [], next: null } }),
  );
  await page.goto("/-/repositories");
  await page.getByRole("button", { name: "Owner · Personal" }).click();
  const ownerDialog = page.getByRole("dialog", {
    name: "Choose repository owner",
  });
  await expect(ownerDialog).toBeVisible();
  await expect(
    ownerDialog.getByRole("button", { name: /Personal/ }),
  ).toBeVisible();
  await expect(
    ownerDialog.getByText(/Switching owner updates both/),
  ).toBeVisible();
  await expectNoAccessibilityViolations(page);
  await page.keyboard.press("Escape");
  await selectTheme(page, "dark");
  await page.getByRole("button", { name: "Owner · Personal" }).click();
  await expectNoAccessibilityViolations(page);
  await page.keyboard.press("Escape");
  await selectTheme(page, "light");
  await page.getByRole("button", { name: "Owner · Personal" }).click();
  await ownerDialog.getByRole("button", { name: /Crab engineering/ }).click();
  await page.getByRole("link", { name: "Import from Git" }).click();
  await expect(page).toHaveURL(`/-/repositories/import?organization=${id}`);
  await expect(page.getByLabel("Owner")).toContainText("Crab engineering");
  await expect(page.getByRole("radio", { name: "Public" })).toBeChecked();
  await expect(page.getByRole("radio", { name: "Private" })).toHaveCount(0);
  await page.getByRole("link", { name: "Create a new repository." }).click();
  await expect(page).toHaveURL(`/-/repositories/new?organization=${id}`);
  await expect(page.getByLabel("Owner")).toContainText("Crab engineering");
  await expect(page.getByRole("radio", { name: "Public" })).toBeChecked();
  await expect(page.getByRole("radio", { name: "Private" })).toHaveCount(0);
});

test("the new repository page names personal repositories by username", async ({
  page,
}) => {
  await session(page);
  await page.route("**/api/organizations", (route) =>
    route.fulfill({ json: { next: null, items: [] } }),
  );
  await page.route("**/api/repos/creation", (route) =>
    route.fulfill({
      json: {
        owner,
        default_branch: "main",
        visibilities: ["private", "public"],
      },
    }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos",
    (route) => {
      const name = new URL(route.request().url()).searchParams.get("name");
      return route.fulfill({
        json: {
          repositories:
            name === "notes" ? [{ id: "existing", owner, name: "notes" }] : [],
        },
      });
    },
  );
  await page.goto("/-/new");
  await expect(page.getByLabel("Owner")).toContainText(owner);
  await expect(page.getByRole("radio", { name: "Private" })).toBeChecked();
  const name = page.getByLabel("Repository name");
  await name.fill("my library");
  await expect(
    page.getByText("Your new repository will be created as my-library."),
  ).toBeVisible();
  await expect(
    page.getByText(`${owner}/my-library is available.`),
  ).toBeVisible();
  await name.fill("notes");
  await expect(
    page.getByText(`The repository ${owner}/notes already exists`),
  ).toBeVisible();
  await expectNoAccessibilityViolations(page);
});

test("the new repository page suggests a username for an account namespace", async ({
  page,
}) => {
  await session(page);
  const fallback = "user-7456000bc221ab0a67cd7d50464b5393";
  await page.route("**/api/organizations", (route) =>
    route.fulfill({ json: { next: null, items: [] } }),
  );
  await page.route("**/api/repos/creation", (route) =>
    route.fulfill({
      json: {
        owner: fallback,
        default_branch: "main",
        visibilities: ["private", "public"],
      },
    }),
  );
  await page.goto("/-/new");
  await expect(
    page.getByRole("link", { name: "Settings › Profile" }),
  ).toHaveAttribute("href", "/-/settings/profile");
  await expect(page.getByLabel("Repository name")).toBeEditable();
});

test("new repository recovers one submission after a reload", async ({
  page,
}) => {
  await session(page);
  let ready = false;
  const repository = {
    id: "6a1b1f4f-2681-458b-b872-6b329c6d79d9",
    owner,
    name: "my-library",
    description: "First repository",
    access: "write",
    can_admin: true,
    archive_version: 0,
    archived: false,
    protection_version: 0,
    protected_branches: [],
  };
  let submission: unknown;
  await page.route(
    (url) => url.pathname === "/api/repos",
    (route) =>
      route.fulfill({ json: { repositories: ready ? [repository] : [] } }),
  );
  await page.route("**/api/repos/creation", (route) => {
    const request = route.request();
    if (request.method() === "GET") {
      return route.fulfill({
        json: {
          owner,
          default_branch: "main",
          visibilities: ["private", "public"],
        },
      });
    }
    expect(request.headers()["x-csrf-token"]).toBe("fixture-csrf");
    const body = request.postDataJSON();
    if (!ready) {
      expect(body).toMatchObject({
        name: "my-library",
        description: "First repository",
        visibility: "private",
      });
      submission = body;
      ready = true;
      return route.abort("failed");
    }
    expect(body).toEqual(submission);
    return route.fulfill({ status: 201, json: repository });
  });
  await page.route(
    (url) => url.pathname === `/api/repos/${owner}/my-library/refs`,
    (route) =>
      route.fulfill({ json: { head: null, default_branch: "main", refs: [] } }),
  );
  await page.goto("/-/repositories");
  await page.getByRole("link", { name: "New repository", exact: true }).click();
  await expect(page).toHaveURL("/-/repositories/new");
  await page.getByLabel("Repository name").fill("my-library");
  await page.getByLabel("Description (optional)").fill("First repository");
  await page
    .getByRole("button", { name: "Create repository", exact: true })
    .click();
  await expect(
    page.getByText("The response was lost.", { exact: false }),
  ).toBeVisible();
  await page.reload();
  await expect(page.getByLabel("Repository name")).toHaveValue("my-library");
  await expect(page.getByLabel("Description (optional)")).toHaveValue(
    "First repository",
  );
  await page
    .getByRole("button", { name: "Create repository", exact: true })
    .click();
  await expect(page).toHaveURL(`/${owner}/my-library`);
  await expect(page.locator(".global-repository h1")).toContainText(
    "my-library",
  );
});

test("a reloaded public import keeps its visibility and takes a fresh source token", async ({
  page,
}) => {
  await session(page);
  let saved: {
    id: string;
    source: string;
    owner: string;
    name: string;
    visibility: "public";
  };
  let state = "running";
  await page.route(
    (url) => url.pathname === "/api/repos",
    (route) =>
      route.fulfill({
        json: {
          repositories:
            state === "succeeded"
              ? [
                  {
                    id: "6a1b1f4f-2681-458b-b872-6b329c6d79d9",
                    owner: saved.owner,
                    name: saved.name,
                    description: "Imported repo",
                    access: "write",
                    can_admin: true,
                    archive_version: 0,
                    archived: false,
                    protection_version: 0,
                    protected_branches: [],
                  },
                ]
              : [],
        },
      }),
  );
  await page.route("**/api/organizations", (route) =>
    route.fulfill({ json: { next: null, items: [] } }),
  );
  await page.route("**/api/repos/creation", (route) =>
    route.fulfill({
      json: {
        owner,
        default_branch: "main",
        visibilities: ["private", "public"],
      },
    }),
  );
  await page.route(`**/api/repos/${owner}/repo/refs`, (route) =>
    route.fulfill({ json: { head: null, default_branch: "main", refs: [] } }),
  );
  await page.route("**/api/imports/git", (route) => {
    const input = route.request().postDataJSON();
    expect(input.token).toBe("fixture-token");
    expect(input.owner).toBe(owner);
    expect(input.visibility).toBe("public");
    saved = {
      id: input.request_id,
      source: input.source,
      owner: input.owner,
      name: input.name,
      visibility: input.visibility,
    };
    return route.fulfill({
      status: 202,
      json: {
        ...saved,
        state: "queued",
        message: "Queued for import",
        resumable: false,
      },
    });
  });
  await page.route("**/api/imports/git/*", (route) => {
    expect(route.request().url()).toContain(saved.id);
    return route.fulfill({
      json: {
        ...saved,
        state,
        resumable: state === "interrupted",
        repository:
          state === "succeeded"
            ? { owner: saved.owner, name: saved.name }
            : undefined,
        message:
          state === "interrupted"
            ? "The import worker stopped reporting progress."
            : "Copying Git history",
      },
    });
  });
  await page.route("**/api/imports/git/*/resume", (route) => {
    expect(route.request().url()).toContain(`/${saved.id}/resume`);
    expect(route.request().headers()["x-csrf-token"]).toBe("fixture-csrf");
    expect(route.request().postDataJSON()).toEqual({
      token: "new-source-token",
    });
    state = "succeeded";
    return route.fulfill({
      status: 202,
      json: {
        ...saved,
        state: "queued",
        message: "Queued to resume import",
        resumable: false,
      },
    });
  });
  await page.goto("/-/repositories");
  await page
    .getByRole("link", { name: "Import from Git", exact: true })
    .click();
  await expect(page).toHaveURL("/-/repositories/import");
  const ownerButton = page.locator("#import-repository-owner");
  const nameInput = page.locator("#import-repository-name");
  await expect(ownerButton).toContainText(owner);
  const ownerBox = await ownerButton.boundingBox();
  const nameBox = await nameInput.boundingBox();
  expect(ownerBox).not.toBeNull();
  expect(nameBox).not.toBeNull();
  expect(Math.abs(ownerBox!.height - nameBox!.height)).toBeLessThanOrEqual(1);
  await page
    .getByLabel("Git source")
    .fill("https://github.com/example/repo.git");
  await expect(nameInput).toHaveValue("repo");
  const tokenInput = page.getByLabel(
    "Source token (optional, HTTPS private repos)",
  );
  await tokenInput.fill("fixture-token");
  await expect(tokenInput).toHaveAttribute("type", "password");
  await page.getByRole("button", { name: "Show source token" }).click();
  await expect(tokenInput).toHaveAttribute("type", "text");
  await page.getByRole("button", { name: "Hide source token" }).click();
  await expect(tokenInput).toHaveAttribute("type", "password");
  const privateRadio = page.getByRole("radio", { name: "Private" });
  const publicRadio = page.getByRole("radio", { name: "Public" });
  await expect(privateRadio).toBeChecked();
  await publicRadio.click();
  await expect(publicRadio).toBeChecked();
  await expectNoAccessibilityViolations(page);
  await selectTheme(page, "dark");
  await expectNoAccessibilityViolations(page);
  await selectTheme(page, "light");
  await page.getByRole("button", { name: "Start import", exact: true }).click();
  await expect(page.getByText("Queued for import")).toBeVisible();
  state = "interrupted";
  await page.reload();
  await expect(
    page.getByText("The import worker stopped reporting progress."),
  ).toBeVisible();
  await expect(page.getByText(`${owner}/repo`, { exact: true })).toBeVisible();
  await expect(tokenInput).toHaveValue("");
  const savedImport = await page.evaluate(() =>
    sessionStorage.getItem(
      'crab:git-import:personal:["https://accounts.example","alice"]',
    ),
  );
  expect(savedImport).toBe(saved!.id);
  await expect(page.getByLabel("Git source")).not.toBeEditable();
  await expect(publicRadio).toBeDisabled();
  await expect(publicRadio).toBeChecked();
  await expect(page.getByLabel("Repository name")).toHaveValue("repo");
  await tokenInput.fill("new-source-token");
  await page
    .getByRole("button", { name: "Resume import", exact: true })
    .click();
  await expect(page).toHaveURL(`/${owner}/repo`);
  await expect(page.locator(".global-repository h1")).toContainText("repo");
});

test("cancelling a failed personal import clears local recovery, unlocks fields, and allows a fresh import", async ({
  page,
}) => {
  await session(page);
  let state: "failed" | "abandoned" | "succeeded" = "failed";
  const submitted: Array<{
    request_id: string;
    source: string;
    owner: string;
    name: string;
    visibility: string;
  }> = [];
  const cancelledIds: string[] = [];
  await page.route("**/api/organizations", (route) =>
    route.fulfill({ json: { items: [], next: null } }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos",
    (route) =>
      route.fulfill({
        json: {
          repositories:
            submitted.length > 1 && state === "succeeded"
              ? [
                  {
                    id: "01900000-0000-7000-8000-000000000777",
                    owner,
                    name: submitted[1]!.name,
                    description: "",
                    default_branch: "main",
                    visibility: submitted[1]!.visibility,
                    mirror: null,
                  },
                ]
              : [],
        },
      }),
  );
  await page.route("**/api/repos/creation", (route) =>
    route.fulfill({
      json: {
        owner,
        default_branch: "main",
        visibilities: ["private", "public"],
      },
    }),
  );
  await page.route(`**/api/repos/${owner}/*/refs`, (route) =>
    route.fulfill({ json: { head: null, default_branch: "main", refs: [] } }),
  );
  await page.route("**/api/imports/git", (route) => {
    const input = route.request().postDataJSON();
    submitted.push(input);
    const jobState = submitted.length === 1 ? "failed" : "succeeded";
    state = jobState;
    return route.fulfill({
      status: 202,
      json: {
        id: input.request_id,
        source: input.source,
        owner: input.owner,
        name: input.name,
        visibility: input.visibility,
        state: jobState,
        resumable: jobState === "failed",
        repository:
          jobState === "succeeded"
            ? { owner: input.owner, name: input.name }
            : undefined,
        message:
          jobState === "failed"
            ? "The Git source could not be cloned or published; verify the URL, access, token, and server capacity"
            : "Repository imported",
      },
    });
  });
  await page.route("**/api/imports/git/*/cancel", (route) => {
    expect(route.request().headers()["x-csrf-token"]).toBe("fixture-csrf");
    const first = submitted[0]!;
    expect(route.request().url()).toContain(`/${first.request_id}/cancel`);
    cancelledIds.push(first.request_id);
    state = "abandoned";
    return route.fulfill({
      json: {
        id: first.request_id,
        source: first.source,
        owner: first.owner,
        name: first.name,
        visibility: first.visibility,
        state: "abandoned",
        resumable: false,
        message: "Import cancelled; temporary artifacts cleaned up.",
      },
    });
  });
  await page.route(
    (url) =>
      /^\/api\/imports\/git\/[^/]+$/.test(url.pathname) &&
      !url.pathname.endsWith("/cancel"),
    (route) => {
      const current = submitted[submitted.length - 1]!;
      return route.fulfill({
        json: {
          id: current.request_id,
          source: current.source,
          owner: current.owner,
          name: current.name,
          visibility: current.visibility,
          state,
          resumable: state === "failed",
          repository:
            state === "succeeded"
              ? { owner: current.owner, name: current.name }
              : undefined,
          message:
            state === "failed"
              ? "The Git source could not be cloned or published; verify the URL, access, token, and server capacity"
              : "Repository imported",
        },
      });
    },
  );

  await page.goto("/-/repositories/import");
  await page
    .getByLabel("Git source")
    .fill("https://github.com/crabbuild/fern.git");
  await page.getByRole("button", { name: "Start import", exact: true }).click();
  await expect(
    page.getByText(
      "The Git source could not be cloned or published; verify the URL, access, token, and server capacity",
    ),
  ).toBeVisible();
  await expect(page.getByLabel("Git source")).not.toBeEditable();
  await expect(
    page.getByRole("button", { name: "Cancel import", exact: true }),
  ).toBeVisible();
  await expectNoAccessibilityViolations(page);
  await selectTheme(page, "dark");
  await expectNoAccessibilityViolations(page);
  await selectTheme(page, "light");

  await page
    .getByRole("button", { name: "Cancel import", exact: true })
    .click();
  expect(cancelledIds).toEqual([submitted[0]!.request_id]);
  await expect(page.getByRole("status")).toContainText(
    "Import cancelled; temporary artifacts cleaned up.",
  );
  await expect(page.getByLabel("Git source")).toBeEditable();
  await expect(page.getByLabel("Git source")).toHaveValue("");
  await expect(page.getByLabel("Repository name")).toBeEditable();
  await expect(page.getByLabel("Repository name")).toHaveValue("");
  const intentKey =
    'crab:git-import:personal:["https://accounts.example","alice"]:intent';
  const storageKey =
    'crab:git-import:personal:["https://accounts.example","alice"]';
  expect(
    await page.evaluate(
      ({ storageKey, intentKey }) => ({
        jobId: sessionStorage.getItem(storageKey),
        intent: sessionStorage.getItem(intentKey),
      }),
      { storageKey, intentKey },
    ),
  ).toEqual({
    jobId: null,
    intent: JSON.stringify({ format: 2, current: null, abandoned: null }),
  });

  await page.reload();
  await expect(page.getByLabel("Git source")).toBeEditable();

  await page
    .getByLabel("Git source")
    .fill("https://github.com/crabbuild/fresh.git");
  await page.getByRole("button", { name: "Start import", exact: true }).click();
  await expect(page).toHaveURL(`/${owner}/fresh`);
  expect(submitted).toHaveLength(2);
  expect(submitted[1]!.request_id).not.toBe(submitted[0]!.request_id);
});

test("repository creation and import alias routes render standalone pages", async ({
  page,
}) => {
  await session(page);
  await page.route("**/api/organizations", (route) =>
    route.fulfill({ json: { next: null, items: [] } }),
  );
  await page.route("**/api/repos/creation", (route) =>
    route.fulfill({
      json: {
        owner,
        default_branch: "main",
        visibilities: ["private", "public"],
      },
    }),
  );
  for (const [path, heading] of [
    ["/-/new", "Create a new repository"],
    ["/-/repositories/new", "Create a new repository"],
    ["/-/import", "Import a repository"],
    ["/-/repositories/import", "Import a repository"],
  ] as const) {
    await page.goto(path);
    await expect(page.getByRole("heading", { name: heading })).toBeVisible();
  }
});

test("repository import keeps the owner compact and preserves the draft when changing destinations", async ({
  page,
}) => {
  await session(page);
  const id = "01900000-0000-7000-8000-000000000010";
  const organization = "Crab engineering and infrastructure operations";
  await page.route("**/api/organizations", (route) =>
    route.fulfill({
      json: {
        next: null,
        items: [
          {
            kind: "member",
            actor: "actor-id",
            role: "owner",
            can_create: true,
            organization: {
              id,
              handle: "platform",
              name: organization,
              description: "",
            },
          },
        ],
      },
    }),
  );
  await page.route(
    `**/api/organizations/${id}/repositories/creation`,
    (route) =>
      route.fulfill({
        json: { owner: "platform", visibilities: ["private"], properties: [] },
      }),
  );
  await page.route("**/api/repos/creation", (route) =>
    route.fulfill({
      json: {
        owner,
        default_branch: "main",
        visibilities: ["private", "public"],
      },
    }),
  );
  await page.goto("/-/repositories/import");
  const source = page.getByRole("group", {
    name: "Source repository",
    exact: true,
  });
  await source.getByLabel("Git source").fill("crabbuild/crab");
  const destination = page.getByRole("group", {
    name: "Destination repository",
    exact: true,
  });
  const ownerButton = destination.getByRole("button", {
    name: "Owner",
    exact: true,
  });
  const nameInput = destination.getByRole("textbox", {
    name: "Repository name",
  });
  await expect(nameInput).toHaveValue("crab");
  const wide = [await ownerButton.boundingBox(), await nameInput.boundingBox()];
  expect(wide[0]!.y).toBeCloseTo(wide[1]!.y, 0);
  expect(wide[0]!.height).toBeCloseTo(wide[1]!.height, 0);
  expect(wide[0]!.width).toBeLessThan(120);
  await expect(ownerButton).toHaveAccessibleDescription(owner);
  await expectNoAccessibilityViolations(page);

  await page.setViewportSize({ width: 390, height: 844 });
  await selectTheme(page, "dark");
  const narrow = [
    await ownerButton.boundingBox(),
    await nameInput.boundingBox(),
  ];
  expect(narrow[0]!.y + narrow[0]!.height).toBeLessThan(narrow[1]!.y);
  expect(narrow[0]!.width).toBeCloseTo(wide[0]!.width, 0);
  await expectNoAccessibilityViolations(page);

  await nameInput.fill("custom-crab");
  await page.getByLabel("Description (optional)").fill("Imported history");
  const token = source.getByLabel(
    "Source token (optional, HTTPS private repos)",
    { exact: true },
  );
  await token.fill("fixture-token");
  await ownerButton.focus();
  await page.keyboard.press("Enter");
  await expect(
    page.getByRole("menuitem", { name: organization }),
  ).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(ownerButton).toBeFocused();
  await ownerButton.click();
  await page.getByRole("menuitem", { name: organization }).click();
  await expect(ownerButton).toHaveAccessibleDescription(organization);
  await expect(source.getByLabel("Git source")).toHaveValue("crabbuild/crab");
  await expect(nameInput).toHaveValue("custom-crab");
  await expect(page.getByLabel("Description (optional)")).toHaveValue(
    "Imported history",
  );
  await expect(token).toHaveValue("");
});

test("new repository aligns owner and name heights and initializes readme, gitignore, and license", async ({
  page,
}) => {
  await session(page);
  await page.route("**/api/organizations", (route) =>
    route.fulfill({ json: { next: null, items: [] } }),
  );
  await page.route("**/api/repos/creation", async (route) => {
    if (route.request().method() === "GET") {
      return route.fulfill({
        json: {
          owner,
          default_branch: "main",
          visibilities: ["private", "public"],
        },
      });
    }
    const body = route.request().postDataJSON() as Record<string, unknown>;
    expect(body.name).toBe("starter-kit");
    expect(body.add_readme).toBe(true);
    expect(body.gitignore_template).toBe("Rust");
    expect(body.license_template).toBe("MIT");
    return route.fulfill({
      status: 201,
      json: { id: "new-repo-id", owner, name: "starter-kit" },
    });
  });
  await page.route(
    (url) => url.pathname === "/api/repos",
    (route) => route.fulfill({ json: { repositories: [], next: null } }),
  );

  await page.goto("/-/new");
  const ownerButton = page.locator("#new-repository-owner");
  const nameInput = page.locator("#new-repository-name");
  await expect(ownerButton).toBeVisible();
  await expect(nameInput).toBeVisible();
  const ownerBox = await ownerButton.boundingBox();
  const nameBox = await nameInput.boundingBox();
  expect(ownerBox).not.toBeNull();
  expect(nameBox).not.toBeNull();
  expect(Math.abs(ownerBox!.height - nameBox!.height)).toBeLessThanOrEqual(1);

  await nameInput.fill("starter-kit");

  const readmeSwitch = page.getByRole("switch", { name: "Add README" });
  await expect(readmeSwitch).toHaveAttribute("aria-checked", "false");
  await readmeSwitch.click();
  await expect(readmeSwitch).toHaveAttribute("aria-checked", "true");

  await page.locator("#new-repository-gitignore").click();
  const gitignoreSearch = page.getByPlaceholder("Search templates");
  await expect(gitignoreSearch).toBeVisible();
  await expectNoAccessibilityViolations(page);
  await gitignoreSearch.fill("Rust");
  await page.getByRole("option", { name: "Rust", exact: true }).click();
  await expect(page.locator("#new-repository-gitignore")).toHaveText("Rust");

  await page.locator("#new-repository-license").click();
  const licenseSearch = page.getByPlaceholder("Search licenses");
  await expect(licenseSearch).toBeVisible();
  await licenseSearch.fill("MIT");
  await page.getByRole("option", { name: "MIT License", exact: true }).click();
  await expect(page.locator("#new-repository-license")).toHaveText(
    "MIT License",
  );

  await expect(
    page.getByText(
      "initialized with README.md, .gitignore (Rust), LICENSE (MIT)",
    ),
  ).toBeVisible();

  await expectNoAccessibilityViolations(page);
  await selectTheme(page, "dark");
  await expectNoAccessibilityViolations(page);
  await selectTheme(page, "light");

  await page.getByRole("button", { name: "Create repository" }).click();
  await expect(page).toHaveURL(`/${owner}/starter-kit`);
});

for (const operation of ["repository", "import"] as const) {
  test(`${operation}: a denied recovery checkpoint prevents the POST`, async ({
    page,
  }) => {
    await session(page);
    let writes = 0;
    await page.route("**/api/organizations", (route) =>
      route.fulfill({ json: { items: [], next: null } }),
    );
    await page.route(
      (url) => url.pathname === "/api/repos",
      (route) => route.fulfill({ json: { repositories: [], next: null } }),
    );
    await page.route("**/api/repos/creation", (route) => {
      if (route.request().method() !== "GET") {
        writes++;
        return route.abort("failed");
      }
      return route.fulfill({
        json: {
          owner: "alice",
          default_branch: "main",
          visibilities: ["private", "public"],
        },
      });
    });
    await page.route("**/api/imports/git", (route) => {
      writes++;
      return route.abort("failed");
    });
    await page.addInitScript(() => {
      const set = Storage.prototype.setItem;
      Storage.prototype.setItem = function (key, value) {
        if (
          key.startsWith("crab:repository-creation:") ||
          key.startsWith("crab:git-import:")
        )
          throw new DOMException("Recovery checkpoint denied", "SecurityError");
        return set.call(this, key, value);
      };
    });
    if (operation === "repository") {
      await page.goto("/-/new");
      await page.getByLabel("Repository name").fill("copyable-name");
      await page
        .getByRole("button", { name: "Create repository", exact: true })
        .click();
      await expect(
        page.getByText("No new changes were sent.", { exact: false }),
      ).toBeVisible();
      await expect(page.getByLabel("Repository name")).toBeEditable();
    } else {
      await page.goto("/-/repositories");
      await page
        .getByRole("link", { name: "Import from Git", exact: true })
        .click();
      await page
        .getByLabel("Git source")
        .fill("https://git.example/team/project.git");
      await page
        .getByRole("button", { name: "Start import", exact: true })
        .click();
      await expect(page.getByRole("alert")).toContainText(
        "Recovery checkpoint denied",
      );
      await expect(page.getByLabel("Git source")).toBeEditable();
    }
    expect(writes).toBe(0);
  });
}

test("a lost repository reply freezes original fields and reuses its request ID", async ({
  page,
}) => {
  await session(page);
  const bodies: unknown[] = [];
  await page.route("**/api/organizations", (route) =>
    route.fulfill({ json: { items: [], next: null } }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos",
    (route) => route.fulfill({ json: { repositories: [] } }),
  );
  await page.route("**/api/repos/creation", (route) => {
    if (route.request().method() === "GET")
      return route.fulfill({
        json: {
          owner,
          default_branch: "main",
          visibilities: ["private", "public"],
        },
      });
    bodies.push(route.request().postDataJSON());
    return route.abort("failed");
  });
  await page.goto("/-/new");
  await page.getByLabel("Repository name").fill("original-name");
  await page
    .getByRole("button", { name: "Create repository", exact: true })
    .click();
  await expect(
    page.getByText("The response was lost.", { exact: false }),
  ).toBeVisible();
  await expect(page.getByLabel("Repository name")).toBeDisabled();
  await expect(page.getByLabel("Description (optional)")).toBeDisabled();
  await page.reload();
  await expect(page.getByLabel("Repository name")).toHaveValue("original-name");
  await page
    .getByRole("button", { name: "Create repository", exact: true })
    .click();
  await expect.poll(() => bodies.length).toBe(2);
  expect(bodies[1]).toEqual(bodies[0]);
});

test("an unreadable repository submission remains exportable and cannot be overwritten", async ({
  page,
}) => {
  await session(page);
  let writes = 0;
  const key =
    'crab:repository-creation:alice:["https://accounts.example","alice"]';
  const raw = JSON.stringify({
    format: 99,
    request_id: "unrecognized",
    name: "Retain this",
  });
  await page.route("**/api/organizations", (route) =>
    route.fulfill({ json: { items: [], next: null } }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos",
    (route) => route.fulfill({ json: { repositories: [] } }),
  );
  await page.route("**/api/repos/creation", (route) => {
    if (route.request().method() !== "GET") {
      writes++;
      return route.abort("failed");
    }
    return route.fulfill({
      json: { owner, default_branch: "main", visibilities: ["private"] },
    });
  });
  await page.addInitScript(({ key, raw }) => sessionStorage.setItem(key, raw), {
    key,
    raw,
  });
  await page.goto("/-/new");
  await page.getByLabel("Repository name").fill("Copyable replacement input");
  await page
    .getByRole("button", { name: "Create repository", exact: true })
    .click();
  await expect(
    page.getByText("Its recovery record has been retained", { exact: false }),
  ).toBeVisible();
  await expect(
    page.getByRole("link", {
      name: "Export saved repository submission",
      exact: true,
    }),
  ).toHaveAttribute("href", /Retain%20this/);
  expect(await page.evaluate((key) => sessionStorage.getItem(key), key)).toBe(
    raw,
  );
  expect(writes).toBe(0);
});

test("an import with unknown status reloads and retries its non-secret original intent", async ({
  page,
}) => {
  await session(page);
  const writes: Array<{ request_id: string; token?: string }> = [];
  await page.route("**/api/organizations", (route) =>
    route.fulfill({ json: { items: [], next: null } }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos",
    (route) => route.fulfill({ json: { repositories: [] } }),
  );
  await page.route("**/api/repos/creation", (route) =>
    route.fulfill({
      json: {
        owner,
        default_branch: "main",
        visibilities: ["private", "public"],
      },
    }),
  );
  await page.route("**/api/imports/git", (route) => {
    writes.push(route.request().postDataJSON());
    return route.abort("failed");
  });
  await page.route("**/api/imports/git/*", (route) =>
    route.fulfill({
      status: 404,
      json: { error: { message: "Import status is unavailable" } },
    }),
  );
  await page.goto("/-/repositories");
  await page
    .getByRole("link", { name: "Import from Git", exact: true })
    .click();
  await page
    .getByLabel("Git source")
    .fill("https://git.example/team/project.git");
  await page
    .getByLabel("Source token (optional, HTTPS private repos)", { exact: true })
    .fill("first-private-token");
  await page.getByRole("button", { name: "Start import", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText(
    "Import status is unavailable",
  );
  await page.setViewportSize({ width: 390, height: 844 });
  await page.reload();
  const recovery = page.getByRole("region", { name: "Original import saved" });
  await expect(recovery.getByRole("alert")).toContainText(
    "Import status is unavailable",
  );
  await expect(
    recovery.getByRole("button", { name: "Retry original import submission" }),
  ).toBeInViewport();
  await expect(page.getByLabel("Git source")).toHaveValue(
    "https://git.example/team/project.git",
  );
  await expect(page.getByLabel("Git source")).not.toBeEditable();
  await expect(
    page.getByLabel("Source token (optional, HTTPS private repos)", {
      exact: true,
    }),
  ).toHaveValue("");
  expect(
    await page.evaluate(() => Object.values(sessionStorage).join(" ")),
  ).not.toContain("first-private-token");
  await page
    .getByLabel("Source token (optional, HTTPS private repos)", { exact: true })
    .fill("replacement-private-token");
  await page
    .getByRole("button", {
      name: "Retry original import submission",
      exact: true,
    })
    .click();
  await expect.poll(() => writes.length).toBe(2);
  expect(writes[1]).toEqual({
    ...writes[0],
    token: "replacement-private-token",
  });
});

test("a delayed import reply cannot expire a different active account", async ({
  page,
}) => {
  let subject = "alice";
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        mode: "oidc",
        csrf: "fixture",
        user: { issuer: "https://accounts.example", subject, name: subject },
      },
    }),
  );
  await page.route("**/api/organizations", (route) =>
    route.fulfill({ json: { items: [], next: null } }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos",
    (route) => route.fulfill({ json: { repositories: [] } }),
  );
  await page.route("**/api/repos/creation", (route) =>
    route.fulfill({
      json: {
        owner: subject,
        default_branch: "main",
        visibilities: ["private"],
      },
    }),
  );
  let started = false;
  let settled = false;
  let release = () => {};
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route("**/api/imports/git", async (route) => {
    started = true;
    await held;
    await route.fulfill({
      status: 401,
      json: { error: { message: "Old import session expired" } },
    });
    settled = true;
  });
  await page.addInitScript(() =>
    window.addEventListener("crab-session-expired", () => {
      document.documentElement.dataset.expired = String(
        Number(document.documentElement.dataset.expired ?? 0) + 1,
      );
    }),
  );
  await page.goto("/-/repositories");
  await page
    .getByRole("link", { name: "Import from Git", exact: true })
    .click();
  await page
    .getByLabel("Git source")
    .fill("https://git.example/team/project.git");
  await page.getByRole("button", { name: "Start import", exact: true }).click();
  await expect.poll(() => started).toBe(true);
  subject = "bob";
  await page.evaluate(() =>
    window.dispatchEvent(new Event("crab-session-expired")),
  );
  await expect(page.locator("#import-repository-owner")).toContainText("bob");
  release();
  await expect.poll(() => settled).toBe(true);
  await page.evaluate(
    () =>
      new Promise<void>((resolve) => requestAnimationFrame(() => resolve())),
  );
  await expect(page.locator("html")).toHaveAttribute("data-expired", "1");
  await expect(page.getByLabel("Git source")).toHaveValue("");
});

test("an unrecognized import checkpoint remains exportable and blocks a replacement write", async ({
  page,
}) => {
  await session(page);
  let writes = 0;
  const key =
    'crab:git-import:personal:["https://accounts.example","alice"]:intent';
  const raw = JSON.stringify({ format: 99, content: "Retain future import" });
  await page.route("**/api/organizations", (route) =>
    route.fulfill({ json: { items: [], next: null } }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos",
    (route) => route.fulfill({ json: { repositories: [] } }),
  );
  await page.route("**/api/repos/creation", (route) =>
    route.fulfill({
      json: { owner, default_branch: "main", visibilities: ["private"] },
    }),
  );
  await page.route("**/api/imports/git", (route) => {
    writes++;
    return route.abort("failed");
  });
  await page.addInitScript(({ key, raw }) => sessionStorage.setItem(key, raw), {
    key,
    raw,
  });
  await page.goto("/-/repositories");
  await page
    .getByRole("link", { name: "Import from Git", exact: true })
    .click();
  await page
    .getByLabel("Git source")
    .fill("https://git.example/team/project.git");
  await page.getByRole("button", { name: "Start import", exact: true }).click();
  await expect(
    page.getByRole("link", {
      name: "Export unrecognized import record",
      exact: true,
    }),
  ).toHaveAttribute("href", /Retain%20future%20import/);
  expect(await page.evaluate((key) => sessionStorage.getItem(key), key)).toBe(
    raw,
  );
  expect(writes).toBe(0);
});

test("standalone import query navigation binds the new organization before any write", async ({
  page,
}) => {
  await session(page);
  const a = "01900000-0000-7000-8000-000000000091";
  const b = "01900000-0000-7000-8000-000000000092";
  const actor = "01900000-0000-7000-8000-000000000093";
  const submitted: string[] = [];
  await page.route("**/api/organizations", (route) =>
    route.fulfill({
      json: {
        next: null,
        items: [a, b].map((id) => ({
          kind: "member",
          actor,
          role: "owner",
          can_create: true,
          organization: {
            id,
            name: id === a ? "Owner A" : "Owner B",
            description: "",
            version: 1,
          },
        })),
      },
    }),
  );
  await page.route("**/api/organizations/*/repositories/creation", (route) =>
    route.fulfill({ json: { visibilities: ["private"], properties: [] } }),
  );
  await page.route(
    "**/api/organizations/*/repositories/imports/git",
    (route) => {
      submitted.push(new URL(route.request().url()).pathname);
      return route.abort("failed");
    },
  );
  await page.goto(`/-/repositories/import?organization=${a}`);
  await expect(page.locator("#import-repository-owner")).toContainText(
    "Owner A",
  );
  await page
    .getByLabel("Git source")
    .fill("https://github.com/example/from-a.git");
  await page.evaluate((id) => {
    history.pushState(null, "", `/-/repositories/import?organization=${id}`);
    dispatchEvent(new PopStateEvent("popstate"));
  }, b);
  await expect(page.locator("#import-repository-owner")).toContainText(
    "Owner B",
  );
  await expect(page.getByLabel("Git source")).toHaveValue("");
  await page
    .getByLabel("Git source")
    .fill("https://github.com/example/from-b.git");
  await page.getByRole("button", { name: "Start import", exact: true }).click();
  await expect.poll(() => submitted.length).toBe(1);
  expect(submitted).toEqual([
    `/api/organizations/${b}/repositories/imports/git`,
  ]);
});

test("standalone personal import status query switches the captured job without issuing", async ({
  page,
}) => {
  await session(page);
  const a = "01900000-0000-7000-8000-000000000094";
  const b = "01900000-0000-7000-8000-000000000095";
  const reads: string[] = [];
  await page.route("**/api/organizations", (route) =>
    route.fulfill({ json: { items: [], next: null } }),
  );
  await page.route("**/api/repos/creation", (route) =>
    route.fulfill({
      json: { owner, default_branch: "main", visibilities: ["private"] },
    }),
  );
  await page.route("**/api/imports/git/*", (route) => {
    expect(route.request().method()).toBe("GET");
    const id = new URL(route.request().url()).pathname.split("/").pop()!;
    reads.push(id);
    return route.fulfill({
      json: {
        id,
        owner,
        name: id === a ? "first" : "second",
        source: `https://github.com/example/${id === a ? "first" : "second"}.git`,
        visibility: "private",
        state: "interrupted",
        resumable: true,
        message: id === a ? "First retained job" : "Second retained job",
      },
    });
  });
  await page.goto(`/-/repositories/import?import=${a}`);
  await expect(
    page.getByText("First retained job", { exact: true }),
  ).toBeVisible();
  await page.evaluate((id) => {
    history.pushState(null, "", `/-/repositories/import?import=${id}`);
    dispatchEvent(new PopStateEvent("popstate"));
  }, b);
  await expect(
    page.getByText("Second retained job", { exact: true }),
  ).toBeVisible();
  await expect(page.getByLabel("Repository name")).toHaveValue("second");
  await expect(page.getByLabel("Owner")).toBeDisabled();
  expect(reads).toContain(a);
  expect(reads).toContain(b);
});

test("GitHub history can resume while the imported repository stays available", async ({
  page,
}) => {
  await session(page);
  await page.route("**/api/organizations", (route) =>
    route.fulfill({ json: { items: [], next: null } }),
  );
  await page.route("**/api/repos/creation", (route) =>
    route.fulfill({
      json: { owner, default_branch: "main", visibilities: ["private"] },
    }),
  );
  const status = {
    id: "",
    source: "https://github.com/org/project.git",
    owner,
    name: "project",
    visibility: "private",
    state: "succeeded",
    message: "Repository imported",
    repository: { owner, name: "project" },
    resumable: false,
    github: {
      state: "running",
      issues: 2,
      pulls: 0,
      labels: 3,
      assignments: 2,
      comments: 0,
      reviews: 0,
      skipped: 0,
      stage: "pulls",
      reviewed_pulls: 0,
      message: null,
    },
  };
  await page.route("**/api/imports/git", (route) => {
    const body = route.request().postDataJSON();
    expect(body.include_issues_and_pulls).toBe(true);
    status.id = body.request_id;
    return route.fulfill({ status: 202, json: status });
  });
  await page.route("**/api/imports/git/*", (route) =>
    route.fulfill({
      json: {
        ...status,
        resumable: true,
        github: {
          ...status.github,
          state: "failed",
          message: "Check token access",
        },
      },
    }),
  );
  await page.route("**/api/imports/git/*/resume", (route) =>
    route.fulfill({
      status: 202,
      json: {
        ...status,
        github: {
          ...status.github,
          state: "succeeded",
          pulls: 1,
          comments: 5,
          reviews: 2,
          stage: "reviews",
          reviewed_pulls: 1,
        },
      },
    }),
  );
  await page.goto("/-/repositories/import");
  const github = page.getByRole("checkbox", {
    name: "Import GitHub issues and pull requests",
  });
  await page
    .getByLabel("Git source")
    .fill("https://git.example/team/project.git");
  await expect(github).toHaveCount(0);
  await page.getByLabel("Git source").fill("org/project");
  await expect(github).not.toBeChecked();
  await github.click();
  await page.getByRole("button", { name: "Start import", exact: true }).click();
  const open = page.getByRole("link", { name: "Open repository" });
  await expect(open).toHaveAttribute("href", "/alice/project");
  await expect(page.getByText(/Importing GitHub history/)).toBeVisible();
  await expect(page.getByText(/Check token access/)).toBeVisible({
    timeout: 12_000,
  });
  await expect(open).toBeVisible();
  await page.getByRole("button", { name: "Resume GitHub history" }).click();
  await expect(page.getByText(/GitHub import complete/)).toBeVisible();
  await expect(
    page.getByText(/3 labels, 2 assignments, 5 comments, 2 reviews/),
  ).toBeVisible();
  await expect(open).toBeVisible();
});
