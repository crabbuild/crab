import { chooseSelectOption } from "./select";
import { expect, test } from "@playwright/test";
import {
  expectNoAccessibilityViolations,
  selectDarkTheme,
} from "./accessibility";

const main = "a".repeat(40);
const oldTag = "b".repeat(40);

test("publishes and browses GitHub-style releases and source tags", async ({
  page,
}) => {
  const releases = [
    {
      number: 1,
      tag_name: "v0.9.0",
      tag_oid: oldTag as string | null,
      target_oid: main,
      title: "Crab 0.9",
      body: "## Highlights\n\n- Browse code without cloning.",
      prerelease: true,
      draft: false,
      version: 1,
      pending_assets: [],
      author: "Alice",
      created_at: 1_700_000_000_000,
      published_at: 1_700_000_000_000 as number | null,
      updated_at: 1_700_000_000_000,
    },
  ];
  let publishedTag: { name: string; oid: string } | undefined;
  let submission: Record<string, unknown> | undefined;

  await page.route("**/api/**", async (route) => {
    const url = new URL(route.request().url());
    if (url.pathname.endsWith("/settings/releases"))
      return route.fulfill({
        json: { version: 0, lock_future_releases: false },
      });
    if (url.pathname === "/api/session")
      return route.fulfill({
        json: { authenticated: true, mode: "local", user: null, csrf: null },
      });
    if (url.pathname === "/api/repos")
      return route.fulfill({
        json: {
          repositories: [
            {
              id: "00000000-0000-4000-8000-000000000099",
              owner: "team",
              name: "project",
              description: "A repository for our team.",
              access: "write",
              can_admin: true,
              archive_version: 0,
              archived: false,
              protection_version: 0,
              protected_branches: [],
            },
          ],
        },
      });
    if (url.pathname.endsWith("/refs"))
      return route.fulfill({
        json: {
          head: { name: "refs/heads/main", oid: main },
          unborn_head: null,
          refs: [
            { name: "refs/heads/main", oid: main },
            { name: "refs/tags/v0.9.0", oid: oldTag, peeled: main },
            ...(publishedTag
              ? [{ name: publishedTag.name, oid: publishedTag.oid }]
              : []),
          ],
          generation: publishedTag ? 2 : 1,
        },
      });
    if (
      url.pathname.endsWith("/releases") &&
      route.request().method() === "POST"
    ) {
      submission = route.request().postDataJSON() as Record<string, unknown>;
      expect(submission.request_id).toMatch(
        /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/,
      );
      expect(submission).toMatchObject({
        tag_name: "v1.0.0",
        target_oid: main,
        title: "Crab 1.0",
        body: "## Changes\n\nA stable release.",
        prerelease: true,
        draft: true,
      });
      const draft = Boolean(submission.draft);
      publishedTag = draft
        ? undefined
        : { name: "refs/tags/v1.0.0", oid: main };
      const release = {
        number: 2,
        tag_name: "v1.0.0",
        tag_oid: draft ? null : main,
        target_oid: main,
        title: "Crab 1.0",
        body: "## Changes\n\nA stable release.",
        prerelease: true,
        draft,
        version: 1,
        pending_assets: [],
        author: "Alice",
        created_at: 1_710_000_000_000,
        published_at: draft ? null : 1_710_000_000_000,
        updated_at: 1_710_000_000_000,
      };
      releases.unshift(release);
      return route.fulfill({ status: 201, json: release });
    }
    if (url.pathname.endsWith("/releases")) {
      const query = url.searchParams.get("query")?.toLowerCase();
      const items = query
        ? releases.filter((release) =>
            [
              release.tag_name,
              release.title,
              release.body,
              release.author,
            ].some((value) => value.toLowerCase().includes(query)),
          )
        : releases;
      return route.fulfill({ json: { items, next: null } });
    }
    if (url.pathname.endsWith("/releases/generate-notes")) {
      expect(url.searchParams.get("target_oid")).toBe(main);
      expect(url.searchParams.get("previous_tag")).toBe("v0.9.0");
      return route.fulfill({
        json: {
          target_oid: main,
          previous_tag: "v0.9.0",
          configuration_file: ".github/release.yml",
          body: `## What's changed\n\n- A generated entry\n\n[Full changelog](/team/project/commits/${main}?since=${oldTag})\n`,
        },
      });
    }
    if (url.pathname.endsWith("/commits") && url.searchParams.has("base")) {
      expect(url.searchParams.get("rev")).toBe(main);
      expect(url.searchParams.get("base")).toBe(oldTag);
      return route.fulfill({
        json: {
          items: [
            {
              oid: main,
              tree: oldTag,
              parents: [oldTag],
              author: "Alice",
              author_seconds: 1_710_000_000,
              message: "Release range commit",
            },
          ],
          next: null,
        },
      });
    }
    const tag = url.pathname.match(/\/releases\/tag\/(.+)$/);
    if (tag) {
      const release = releases.find(
        (release) => release.tag_name === decodeURIComponent(tag[1]),
      );
      return route.fulfill(
        release
          ? { json: release }
          : { status: 404, json: { error: { message: "Release not found" } } },
      );
    }
    const detail = url.pathname.match(/\/releases\/(\d+)$/);
    if (detail) {
      const index = releases.findIndex(
        (release) => release.number === Number(detail[1]),
      );
      if (index < 0)
        return route.fulfill({
          status: 404,
          json: { error: { message: "Release not found" } },
        });
      if (route.request().method() === "PATCH") {
        const edit = route.request().postDataJSON() as Record<string, unknown>;
        expect(edit.version).toBe(releases[index].version);
        const draft = Boolean(edit.draft);
        if (releases[index].draft && !draft)
          publishedTag = { name: "refs/tags/v1.0.0", oid: main };
        releases[index] = {
          ...releases[index],
          title: String(edit.title),
          body: String(edit.body),
          prerelease: Boolean(edit.prerelease),
          draft,
          tag_oid: draft ? releases[index].tag_oid : main,
          published_at: draft ? null : 1_720_000_000_000,
          version: releases[index].version + 1,
          updated_at: 1_720_000_000_000,
        };
        return route.fulfill({ json: releases[index] });
      }
      if (route.request().method() === "DELETE") {
        expect(route.request().postDataJSON()).toEqual({
          version: releases[index].version,
        });
        releases.splice(index, 1);
        return route.fulfill({ status: 204 });
      }
      return route.fulfill({
        json: releases[index],
      });
    }
    return route.fulfill({
      status: 404,
      json: { error: { message: "Not found" } },
    });
  });

  await page.setViewportSize({ width: 1600, height: 900 });
  await page.goto("/team/project/releases");
  await expect(
    page.getByRole("heading", { name: "Releases", level: 2 }),
  ).toBeVisible();
  expect(
    Math.round((await page.locator(".discussion-sidebar").boundingBox())!.x),
  ).toBe(0);
  const releasesNav = page.getByRole("navigation", {
    name: "Releases and tags",
  });
  await expect(releasesNav).toContainText("ReleasesTags");
  const releasesLink = releasesNav.getByRole("link", {
    name: "Releases",
    exact: true,
  });
  const tagsLink = releasesNav.getByRole("link", { name: "Tags", exact: true });
  expect(await releasesLink.locator("svg").innerHTML()).not.toBe(
    await tagsLink.locator("svg").innerHTML(),
  );
  await expect(releasesLink).toHaveCSS("box-shadow", "none");
  await expect(releasesLink).toHaveCSS("border-left-width", "0px");
  await expect(page.getByRole("heading", { name: "Crab 0.9" })).toBeVisible();
  await expect(
    page
      .getByLabel("Release list")
      .getByRole("link", { name: "Crab 0.9", exact: true }),
  ).toBeVisible();
  await expect(
    page.getByRole("search", { name: "Search releases" }),
  ).toBeVisible();
  await expect(
    page.getByRole("heading", { name: "Release list" }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Compare" }).first().click();
  await expect(page.getByText("Choose a tag to compare")).toBeVisible();
  await expect(page.getByRole("link", { name: "View all tags" })).toBeVisible();
  await page.getByRole("button", { name: "Close tag compare" }).click();
  await page.getByRole("button", { name: "Collapse sidebar" }).click();
  await expect(page.getByRole("heading", { name: "Release list" })).toHaveCount(
    0,
  );
  await page.getByRole("button", { name: "Expand sidebar" }).click();
  await expect(
    page.getByRole("heading", { name: "Release list" }),
  ).toBeVisible();
  await expect(page.getByText("Browse code without cloning.")).toBeVisible();
  await expect(page.getByText("Pre-release")).toBeVisible();
  const sourceArchiveLink = page.getByRole("link", {
    name: "Source code (zip)",
  });
  await expect(sourceArchiveLink).toHaveAttribute(
    "href",
    /archive\?rev=refs%2Ftags%2Fv0\.9\.0/,
  );
  await expect(sourceArchiveLink).toHaveCSS("display", "flex");
  const iconBox = await sourceArchiveLink.locator("svg").boundingBox();
  const nameBox = await sourceArchiveLink
    .locator(".release-asset-name")
    .boundingBox();
  expect(iconBox).not.toBeNull();
  expect(nameBox).not.toBeNull();
  expect(nameBox!.x).toBeGreaterThan(iconBox!.x);
  expect(Math.abs(nameBox!.y - iconBox!.y)).toBeLessThan(10);
  await page.getByLabel("Find a release").fill("browse code");
  await page.getByLabel("Find a release").press("Enter");
  await expect(page).toHaveURL(/query=browse\+code/);
  await expect(page.getByRole("heading", { name: "Crab 0.9" })).toBeVisible();
  await page.getByLabel("Find a release").fill("missing release");
  await page.getByLabel("Find a release").press("Enter");
  await expect(page.getByText("There aren’t any releases here")).toBeVisible();
  await page.getByLabel("Find a release").fill("");
  await page.getByLabel("Find a release").press("Enter");
  await expectNoAccessibilityViolations(page);

  await page.getByRole("link", { name: "Tags", exact: true }).click();
  await expect(page).toHaveURL(/\/tags$/);
  await expect(
    page.getByRole("heading", { name: "Tags", level: 2 }),
  ).toBeVisible();
  expect(
    Math.round((await page.locator(".discussion-sidebar").boundingBox())!.x),
  ).toBe(0);
  await expect(
    page
      .getByRole("navigation", { name: "Releases and tags" })
      .getByRole("link", { name: "Tags", exact: true }),
  ).toHaveAttribute("aria-current", "page");
  await expect(
    page.getByRole("link", { name: "Download zip" }),
  ).toHaveAttribute("href", /archive\?rev=refs%2Ftags%2Fv0\.9\.0/);
  await expect(page.getByRole("link", { name: "Notes" })).toBeVisible();
  await expect(page.getByRole("link", { name: "Downloads" })).toBeVisible();
  await page.getByRole("link", { name: "Releases", exact: true }).click();

  await page.getByRole("link", { name: "Draft a new release" }).click();
  await expect(
    page.getByRole("heading", { name: "New release" }),
  ).toBeVisible();
  await expect(
    page.getByRole("heading", { name: "Tagging suggestions" }),
  ).toBeVisible();
  await expect(
    page.getByRole("heading", { name: "Semantic versioning" }),
  ).toBeVisible();
  await page.getByLabel("Tag name").fill("v1.0.0");
  await chooseSelectOption(page.getByLabel("Target"), "refs/heads/main");
  await page.getByLabel("Release title").fill("Crab 1.0");
  await page
    .getByRole("textbox", { name: "Release notes", exact: true })
    .fill("## Changes\n\nA stable release.");
  await page.getByLabel("Set as a pre-release").check();
  await expectNoAccessibilityViolations(page);
  await page.getByRole("button", { name: "Save draft" }).click();

  await expect(page).toHaveURL(/\/releases\/tag\/v1\.0\.0$/);

  await expect(page.getByRole("heading", { name: "Crab 1.0" })).toBeVisible();
  await expect(page.getByText("A stable release.")).toBeVisible();
  await expect(page.getByText("Draft", { exact: true })).toBeVisible();
  await expect(
    page.getByRole("link", { name: "Source code (zip)" }),
  ).toHaveCount(0);
  expect(publishedTag).toBeUndefined();
  expect(submission).toBeDefined();

  await page.getByRole("button", { name: "Edit Crab 1.0" }).click();
  await expect(page).toHaveURL(/\/releases\/edit\/v1\.0\.0$/);
  await expect(page.getByLabel("Release title")).toHaveValue("Crab 1.0");
  await page.getByLabel("Release title").fill("Crab 1.0 final");
  await page
    .getByRole("textbox", { name: "Release notes", exact: true })
    .fill("Updated release notes.");
  await chooseSelectOption(page.getByLabel("Previous tag"), "refs/tags/v0.9.0");
  await page.getByRole("button", { name: "Generate release notes" }).click();
  await page.getByText("Preview notes since v0.9.0").click();
  await expect(
    page.getByText(".github/release.yml", { exact: true }),
  ).toBeVisible();
  await expect(page.getByText("A generated entry")).toBeVisible();
  await expectNoAccessibilityViolations(page);
  await page.getByRole("button", { name: "Insert generated notes" }).click();
  await expect(
    page.getByRole("textbox", { name: "Release notes", exact: true }),
  ).toHaveValue(
    `Updated release notes.\n\n## What's changed\n\n- A generated entry\n\n[Full changelog](/team/project/commits/${main}?since=${oldTag})\n`,
  );
  await page.getByLabel("Set as a pre-release").uncheck();
  await page.getByRole("button", { name: "Save draft" }).click();
  await expect(page).toHaveURL(/\/releases\/tag\/v1\.0\.0$/);
  await expect(
    page.getByRole("heading", { name: "Crab 1.0 final" }),
  ).toBeVisible();
  await expect(page.getByText("Updated release notes.")).toBeVisible();
  await expect(page.getByText("A generated entry")).toBeVisible();
  await expect(page.getByText("Pre-release")).toHaveCount(0);
  await expect(page.getByText("Draft", { exact: true })).toBeVisible();

  await page.getByRole("link", { name: "Full changelog" }).click();
  await expect(page.getByText("Commits since")).toBeVisible();
  await expect(
    page.getByRole("link", { name: "Release range commit" }),
  ).toBeVisible();
  await page.goBack();
  await page.getByRole("button", { name: "Edit Crab 1.0 final" }).click();
  await page.getByRole("button", { name: "Publish release" }).click();
  await expect(page.getByText("Draft", { exact: true })).toHaveCount(0);
  await expect(page.getByText("Latest", { exact: true })).toBeVisible();
  await expect(
    page.getByRole("link", { name: "Source code (zip)" }),
  ).toBeVisible();
  expect(publishedTag).toEqual({ name: "refs/tags/v1.0.0", oid: main });

  await page.goto("/team/project/releases/latest");
  await expect(
    page.getByRole("heading", { name: "Crab 1.0 final" }),
  ).toBeVisible();
  await expect(page.getByText("Latest", { exact: true })).toBeVisible();

  await page.getByRole("button", { name: "Edit Crab 1.0 final" }).click();
  await page.getByLabel("Release title").fill("Crab 1.0 patched");
  await page.getByRole("button", { name: "Update release" }).click();
  await expect(
    page.getByRole("heading", { name: "Crab 1.0 patched" }),
  ).toBeVisible();
  await selectDarkTheme(page);
  await page.setViewportSize({ width: 390, height: 800 });
  await expectNoAccessibilityViolations(page);
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth),
  ).toBeLessThanOrEqual(390);

  await page.getByRole("button", { name: "Delete Crab 1.0 patched" }).click();
  await expect(page.getByText("Delete this release?")).toBeVisible();
  await expect(page.getByText(/Tag v1\.0\.0 will remain/)).toBeVisible();
  await expectNoAccessibilityViolations(page);
  await page.getByRole("button", { name: "Delete this release" }).click();
  await expect(page).toHaveURL(/\/releases$/);
  await expect(page.getByRole("heading", { name: "Crab 0.9" })).toBeVisible();
  await expect(
    page.getByRole("heading", { name: "Crab 1.0 patched" }),
  ).toHaveCount(0);
  await page.getByRole("link", { name: "Tags", exact: true }).click();
  await expect(page.getByRole("link", { name: "v1.0.0" })).toBeVisible();
});

test("attaches binaries from New release and shows Latest release on repository overview", async ({
  page,
}) => {
  const release = {
    number: 1,
    tag_name: "v2.0.0",
    tag_oid: main as string | null,
    target_oid: main,
    title: "Crab 2.0",
    body: "## Highlights\n\n- Attached release binary.",
    prerelease: false,
    draft: false,
    version: 1,
    assets: [] as Array<{
      id: string;
      name: string;
      content_type: string;
      size: number;
      digest: string;
      uploader: string;
      created_at: number;
    }>,
    pending_assets: [],
    author: "Alice",
    created_at: Date.now() - 3_600_000,
    published_at: (Date.now() - 3_600_000) as number | null,
    updated_at: Date.now() - 3_600_000,
  };
  let created = false;
  let uploadedAsset = false;

  await page.route("**/api/**", async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    if (url.pathname.endsWith("/settings/releases"))
      return route.fulfill({
        json: { version: 0, lock_future_releases: false },
      });
    if (url.pathname === "/api/session")
      return route.fulfill({
        json: {
          authenticated: true,
          mode: "oidc",
          sign_in_id: "00000000-0000-4000-8000-000000000001",
          csrf: "fixture-csrf",
          user: {
            issuer: "https://identity.example",
            subject: "alice",
            name: "Alice",
          },
        },
      });
    if (url.pathname === "/api/repos")
      return route.fulfill({
        json: {
          repositories: [
            {
              id: "00000000-0000-4000-8000-000000000099",
              owner: "team",
              name: "project",
              description: "A repository for our team.",
              access: "write",
              can_admin: true,
              archive_version: 0,
              archived: false,
              protection_version: 0,
              protected_branches: [],
            },
          ],
        },
      });
    if (url.pathname.endsWith("/refs"))
      return route.fulfill({
        json: {
          head: { name: "refs/heads/main", oid: main },
          unborn_head: null,
          refs: [{ name: "refs/heads/main", oid: main }],
          generation: 1,
        },
      });
    if (url.pathname.endsWith("/tree"))
      return route.fulfill({
        json: {
          items: [],
          next: null,
          commit: main,
          directory_oid: oldTag,
          generation: 1,
        },
      });
    if (url.pathname.endsWith("/tree-attribution"))
      return route.fulfill({
        json: {
          state: "ready",
          items: [],
          commit: main,
          directory_oid: oldTag,
          generation: 1,
        },
      });
    if (url.pathname.endsWith("/commit"))
      return route.fulfill({
        json: {
          oid: main,
          tree: oldTag,
          parents: [],
          author: "Alice",
          author_seconds: 1_710_000_000,
          message: "Initial commit",
        },
      });
    if (url.pathname.endsWith("/commits"))
      return route.fulfill({
        json: {
          items: [
            {
              oid: main,
              tree: oldTag,
              parents: [],
              author: "Alice",
              author_seconds: 1_710_000_000,
              message: "Initial commit",
            },
          ],
          next: null,
        },
      });
    if (url.pathname.endsWith("/releases") && request.method() === "POST") {
      created = true;
      return route.fulfill({ status: 201, json: release });
    }
    if (
      url.pathname.endsWith("/releases/1/assets") &&
      request.method() === "POST"
    ) {
      uploadedAsset = true;
      const name = url.searchParams.get("name") ?? "app.tar.gz";
      release.assets.push({
        id: url.searchParams.get("request_id") ?? "asset-1",
        name,
        content_type: "application/gzip",
        size: Number(url.searchParams.get("size") ?? 12),
        digest: `sha256:${url.searchParams.get("sha256")}`,
        uploader: "Alice",
        created_at: Date.now(),
      });
      release.version += 1;
      return route.fulfill({ json: release });
    }
    if (url.pathname.endsWith("/pulls/recent-pushes"))
      return route.fulfill({
        json: { base_ref: "refs/heads/main", items: [] },
      });
    if (url.pathname.endsWith("/releases"))
      return route.fulfill({
        json: { items: created ? [release] : [], next: null },
      });
    if (url.pathname.endsWith("/releases/tag/v2.0.0"))
      return route.fulfill({ json: release });
    return route.fulfill({ status: 404, json: { error: "not found" } });
  });

  await page.goto("/team/project/releases/new");
  await page.getByLabel("Tag name").fill("v2.0.0");
  await page.getByLabel("Release title").fill("Crab 2.0");
  await page
    .getByRole("textbox", { name: "Release notes", exact: true })
    .fill("## Highlights\n\n- Attached release binary.");
  await page.locator('.release-dropzone input[type="file"]').setInputFiles({
    name: "crab-linux-arm64.tar.gz",
    mimeType: "application/gzip",
    buffer: Buffer.from("binary-bytes"),
  });
  await expect(page.getByText("crab-linux-arm64.tar.gz")).toBeVisible();
  await page.getByRole("button", { name: "Publish release" }).click();

  await expect(page).toHaveURL(/\/releases\/tag\/v2\.0\.0$/);
  expect(uploadedAsset).toBe(true);
  await expect(
    page.getByRole("link", { name: /crab-linux-arm64\.tar\.gz/ }),
  ).toBeVisible();
  await expect(page.getByText("Latest", { exact: true })).toBeVisible();

  await page.goto("/team/project");
  const aboutSidebar = page.getByRole("complementary", {
    name: "About this repository",
  });
  await expect(
    aboutSidebar.getByRole("link", { name: "Releases" }),
  ).toBeVisible();
  await expect(aboutSidebar.getByText("Crab 2.0")).toBeVisible();
  await expect(aboutSidebar.getByText("Latest", { exact: true })).toBeVisible();
});
