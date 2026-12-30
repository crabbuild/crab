import { expect, test, type Page } from "@playwright/test";
import {
  expectNoAccessibilityViolations,
  selectDarkTheme,
  selectTheme,
} from "../accessibility";
import { mockPullRequest } from "./fixture";

function hexPath(path: string) {
  return Array.from(new TextEncoder().encode(path), (byte) =>
    byte.toString(16).padStart(2, "0"),
  ).join("");
}

function fakeHash(seed: string) {
  let out = "";
  while (out.length < 64) {
    out += seed
      .split("")
      .map((ch) => ((ch.charCodeAt(0) + out.length) % 16).toString(16))
      .join("");
  }
  return out.slice(0, 64);
}

async function setupMultiFilePull(
  page: Page,
  paths: string[],
  options: { withThreadOnFirst?: boolean; context?: string } = {},
) {
  const fixture = await mockPullRequest(page);
  const { withThreadOnFirst = true, context = "" } = options;
  const changes = paths.map((path, index) => {
    const pathHex = hexPath(path);
    return {
      path,
      path_hex: pathHex,
      kind:
        index % 5 === 1 ? "Added" : index % 7 === 3 ? "Deleted" : "Modified",
      old:
        index % 5 === 1
          ? null
          : {
              path,
              path_hex: pathHex,
              kind: "Blob",
              oid: "c".repeat(40),
              mode: "100644",
            },
      new:
        index % 7 === 3
          ? null
          : {
              path,
              path_hex: pathHex,
              kind: "Blob",
              oid: "d".repeat(40),
              mode: "100644",
            },
      view_id: `${fakeHash(`path:${index}:${path}`)}${fakeHash(`rev:${index}:${path}`)}`,
    };
  });

  if (!withThreadOnFirst) {
    fixture.threads.length = 0;
  } else {
    fixture.threads[0].path = changes[0].path;
    fixture.threads[0].path_hex = changes[0].path_hex;
  }

  let saved = { version: 0, files: {} as Record<string, string> };

  await page.route("**/api/repos/team/project/changes?**", (route) =>
    route.fulfill({
      json: {
        base: fixture.mergeBase,
        base_tip: fixture.pull().base_oid,
        commit: fixture.pull().head_oid,
        generation: 2,
        changes,
      },
    }),
  );

  await page.route("**/api/repos/team/project/diff?**", (route) => {
    const pathHex =
      new URL(route.request().url()).searchParams.get("path_hex") ?? "";
    const match =
      changes.find((change) => change.path_hex === pathHex) ?? changes[0];
    return route.fulfill({
      json: {
        base: fixture.mergeBase,
        commit: fixture.pull().head_oid,
        path: match.path,
        old: match.old
          ? {
              oid: "c".repeat(40),
              size: 16,
              mode: "100644",
              classification: "OrdinaryGit",
              text: `${context}Old ${match.path}\n`,
              text_truncated: false,
            }
          : null,
        new: match.new
          ? {
              oid: "d".repeat(40),
              size: 16,
              mode: "100644",
              classification: "OrdinaryGit",
              text: `${context}New ${match.path}\n`,
              text_truncated: false,
            }
          : null,
      },
    });
  });

  await page.route(
    (url) => url.pathname === "/api/repos/team/project/pulls/1/viewed",
    (route) => {
      if (route.request().method() === "PUT") {
        const input = route.request().postDataJSON() as {
          version: number;
          file: string;
          viewed: boolean;
        };
        const pathKey = input.file.slice(0, 64);
        const revKey = input.file.slice(64);
        const nextFiles = { ...saved.files };
        if (input.viewed) nextFiles[pathKey] = revKey;
        else delete nextFiles[pathKey];
        saved = { version: saved.version + 1, files: nextFiles };
        return route.fulfill({ json: { version: saved.version } });
      }
      return route.fulfill({ json: { ...saved, next: null } });
    },
  );

  await page.route(
    (url) => url.pathname === "/api/repos/team/project/pulls/1/lock",
    (route) =>
      route.fulfill({
        json: {
          version: 0,
          locked: false,
          reason: null,
          can_manage: true,
          can_post: true,
        },
      }),
  );

  return { fixture, changes };
}

test("narrow screens keep all four PR tabs visible and title merge status jumps to requirements", async ({
  page,
}) => {
  await setupMultiFilePull(page, [
    "src/app.ts",
    "src/lib/diff.ts",
    "docs/review.md",
  ]);
  await page.setViewportSize({ width: 360, height: 844 });
  await page.goto("/team/project/pull/1/files");

  const tabsNav = page.getByRole("navigation", { name: "Pull request" });
  const navBox = (await tabsNav.boundingBox())!;
  for (const label of ["Conversation", "Commits", "Checks", "Files changed"]) {
    const link = tabsNav.getByRole("link", { name: label, exact: true });
    await expect(link).toBeVisible();
    const box = (await link.boundingBox())!;
    expect(box.x).toBeGreaterThanOrEqual(0);
    expect(box.x + box.width).toBeLessThanOrEqual(360);
    expect(box.y).toBeGreaterThanOrEqual(navBox.y);
    expect(box.y + box.height).toBeLessThanOrEqual(
      navBox.y + navBox.height + 1,
    );
  }
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth),
  ).toBeLessThanOrEqual(360);
  await selectTheme(page, "light");
  await expectNoAccessibilityViolations(page);

  await selectDarkTheme(page);
  const mergeJump = page.getByRole("link", {
    name: /Merging blocked — jump to merge requirements/,
  });
  await expect(mergeJump).toBeVisible();
  await mergeJump.click();
  await expect(page).toHaveURL(/\/pull\/1#merge-requirements$/);
  const mergeRegion = page.getByRole("region", { name: "Merge status" });
  await expect(mergeRegion).toBeVisible();
  await expect(mergeRegion).toBeFocused();
  await expectNoAccessibilityViolations(page);
});

test("Files changed combines review action, viewed progress, conversation controls, and file-by-file navigation", async ({
  page,
}) => {
  await setupMultiFilePull(page, [
    "src/app.ts",
    "src/lib/diff.ts",
    "docs/review.md",
  ]);
  await page.setViewportSize({ width: 1280, height: 900 });
  await page.goto("/team/project/pull/1/files");

  const contextBar = page.locator(".pull-context-bar");
  await expect(contextBar).toContainText("#1");
  await expect(
    contextBar.getByRole("button", { name: "Review changes", exact: true }),
  ).toBeVisible();

  const workspace = page.locator(".change-workspace.change-workspace-full");
  await expect(workspace).toBeVisible();
  const workspaceBox = (await workspace.boundingBox())!;
  expect(workspaceBox.width).toBeGreaterThanOrEqual(1278);

  const reviewBar = workspace.locator(".pull-review-bar");
  await expect(
    reviewBar.getByRole("progressbar", { name: "Files viewed" }),
  ).toBeVisible();
  await expect(reviewBar).toContainText("0 of 3 files viewed");
  await expect(
    reviewBar.getByRole("button", { name: "Previous unresolved" }),
  ).toBeVisible();
  await expect(
    reviewBar.getByRole("button", { name: "Next unresolved" }),
  ).toBeVisible();

  const contextBox = (await contextBar.boundingBox())!;
  expect(contextBox.y + contextBox.height).toBeLessThanOrEqual(
    workspaceBox.y + 1,
  );

  // Folders in the changed file tree expand and collapse on click like RepositoryTree.
  const srcFolder = page
    .locator(".change-file-tree")
    .getByRole("treeitem", { name: "src", exact: true });
  await expect(srcFolder).toHaveAttribute("aria-expanded", "true");
  await srcFolder.click();
  await expect(srcFolder).toHaveAttribute("aria-expanded", "false");
  await srcFolder.click();
  await expect(srcFolder).toHaveAttribute("aria-expanded", "true");

  // Scrolling down keeps the context bar and left file tree pinned without overlap.
  await page.evaluate(() => window.scrollTo(0, 400));
  const pinnedContext = (await contextBar.boundingBox())!;
  const pinnedTree = (await page.locator(".change-tree-pane").boundingBox())!;
  const pinnedToolbar = (await page
    .locator(".change-workspace-toolbar")
    .boundingBox())!;
  expect(pinnedContext.y).toBeLessThanOrEqual(2);
  expect(pinnedTree.y).toBeGreaterThanOrEqual(
    pinnedContext.y + pinnedContext.height - 2,
  );
  expect(pinnedToolbar.y).toBeGreaterThanOrEqual(
    pinnedContext.y + pinnedContext.height - 2,
  );
  await page.evaluate(() => window.scrollTo(0, 0));

  await expect(
    page
      .getByRole("navigation", { name: "Pull request" })
      .getByRole("link", { name: "Files changed", exact: true }),
  ).toContainText("3");

  // Toggle pull request description drawer on Files changed
  await page
    .getByRole("button", { name: "Toggle pull request description panel" })
    .click();
  const drawer = page.getByRole("complementary", {
    name: "Pull request description",
  });
  await expect(drawer).toBeVisible();
  await expect(drawer).toContainText("Please review.");
  await page.getByRole("button", { name: "Close description panel" }).click();
  await expect(drawer).toHaveCount(0);

  // Toggle file tree sidebar and verify inline filter fallback appears
  await page.getByRole("button", { name: "Hide file tree" }).click();
  await expect(
    page.getByRole("searchbox", { name: "Filter changed files" }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Show file tree" }).click();

  // Inline review threads render directly inside diffs, not repeated below.
  await expect(page.locator(".diff-panel #review-thread-1")).toBeVisible();
  await expect(page.locator(".inline-review-list")).toHaveCount(0);

  // Switch review modes through the Diff settings gear menu
  await page
    .getByRole("button", { name: "Diff settings", exact: true })
    .click();
  await page.getByRole("button", { name: "File by file", exact: true }).click();
  await page.keyboard.press("Escape");
  await expect(page.locator(".diff-panel")).toHaveCount(1);
  await expect(page.getByText("File 1 of 3").first()).toBeVisible();
  await expect(page.locator(".diff-panel h4")).toHaveText("src/app.ts");

  await page
    .getByRole("button", { name: "Mark viewed & next", exact: true })
    .first()
    .click();
  await expect(reviewBar).toContainText("1 of 3 files viewed");
  await expect(page.getByText("File 2 of 3").first()).toBeVisible();
  await expect(page.locator(".diff-panel h4")).toHaveText("src/lib/diff.ts");

  await page
    .getByRole("button", { name: "Previous file", exact: true })
    .first()
    .click();
  await expect(page.locator(".diff-panel h4")).toHaveText("src/app.ts");
  await expect(
    page.getByRole("button", { name: "Next unviewed", exact: true }).first(),
  ).toBeVisible();
  await page
    .getByRole("button", { name: "Next unviewed", exact: true })
    .first()
    .click();
  await expect(page.locator(".diff-panel h4")).toHaveText("src/lib/diff.ts");

  await page
    .getByRole("button", { name: "Diff settings", exact: true })
    .click();
  await page.getByRole("button", { name: "All files", exact: true }).click();
  await page.keyboard.press("Escape");
  await expect(page.locator(".diff-panel")).toHaveCount(3);
  await expect(
    page.getByRole("button", { name: "Expand diff for src/app.ts" }),
  ).toHaveAttribute("aria-expanded", "false");

  await page
    .getByRole("button", { name: "Previous unresolved", exact: true })
    .click();
  await expect(
    page.getByRole("button", { name: "Collapse diff for src/app.ts" }),
  ).toHaveAttribute("aria-expanded", "true");
  await expect(page.locator("#review-thread-1")).toBeFocused();
  await expectNoAccessibilityViolations(page);
});

test("extremely large pull requests progressively batch All files and offer single-file review mode", async ({
  page,
}) => {
  const paths = Array.from(
    { length: 120 },
    (_, index) =>
      `packages/mod-${String(Math.floor(index / 10)).padStart(2, "0")}/file-${String(index + 1).padStart(3, "0")}.ts`,
  );
  await setupMultiFilePull(page, paths, { withThreadOnFirst: false });
  await page.setViewportSize({ width: 1280, height: 900 });
  await page.goto("/team/project/pull/1/files");

  await expect(
    page.getByRole("heading", { name: "120 changed files", exact: true }),
  ).toBeVisible();
  await expect(
    page.getByText(
      /This page is optimized for large pull requests \(120 files\)/,
    ),
  ).toBeVisible();
  await expect(page.locator(".diff-panel")).toHaveCount(40);
  await expect(page.getByText("Showing 40 of 120 files")).toBeVisible();
  await expectNoAccessibilityViolations(page);

  await page.getByRole("button", { name: "Show 40 more", exact: true }).click();
  await expect(page.locator(".diff-panel")).toHaveCount(80);

  // The current file follows the scroll position one frame later.
  await page.evaluate(() => window.scrollTo(0, 0));
  await expect(
    page.getByRole("treeitem", { name: "file-001.ts" }),
  ).toHaveAttribute("aria-selected", "true");
  await page
    .getByRole("button", { name: "Switch to single file mode", exact: true })
    .click();
  await expect(page.locator(".diff-panel")).toHaveCount(1);
  await expect(page.getByText("File 1 of 120").first()).toBeVisible();

  await page
    .getByRole("button", { name: "Next file", exact: true })
    .first()
    .click();
  await expect(page.getByText("File 2 of 120").first()).toBeVisible();

  await page
    .getByRole("button", { name: "Show all files", exact: true })
    .click();
  await expect(page.locator(".diff-panel")).toHaveCount(80);
});

test("conversation overview summary and date-grouped commits match GitHub workflow", async ({
  page,
}) => {
  await setupMultiFilePull(page, ["src/app.ts", "README.md"]);
  await page.setViewportSize({ width: 1280, height: 900 });
  await page.goto("/team/project/pull/1");

  const conversationBox = (await page
    .locator(".pull-conversation")
    .boundingBox())!;
  expect(conversationBox.width).toBeGreaterThan(880);
  await expect(
    page
      .locator(".pull-header-shell")
      .getByRole("button", { name: "Lock conversation", exact: true }),
  ).toHaveCount(0);
  const sidebar = page.getByRole("complementary", { name: "Metadata" });
  await expect(
    sidebar.getByRole("button", { name: "Convert to draft", exact: true }),
  ).toBeVisible();
  await expect(
    sidebar.getByRole("button", { name: "Close pull request", exact: true }),
  ).toBeVisible();
  await expect(
    sidebar.getByRole("button", { name: "Lock conversation", exact: true }),
  ).toBeVisible();
  await expect(
    sidebar.getByRole("button", {
      name: "Copy pull request link",
      exact: true,
    }),
  ).toBeVisible();

  const overview = page.getByRole("region", {
    name: "Pull request status summary",
  });
  await expect(overview).toBeVisible();
  await expect(overview).toContainText("Merging blocked");
  await expect(overview).toContainText("1 pending");
  await expect(overview).toContainText("0 of 1 required");
  const reviewThreadsSection = page.getByRole("region", {
    name: "Review conversations",
  });
  await expect(reviewThreadsSection).toBeVisible();
  await expect(
    reviewThreadsSection.locator(".review-code-snippet"),
  ).toBeVisible();
  await expect(
    reviewThreadsSection.getByRole("link", { name: "View file" }),
  ).toBeVisible();
  await selectTheme(page, "light");
  await expectNoAccessibilityViolations(page);
  await selectDarkTheme(page);
  await expectNoAccessibilityViolations(page);

  await page
    .getByRole("navigation", { name: "Pull request" })
    .getByRole("link", { name: "Commits", exact: true })
    .click();
  await expect(page.getByText(/Commits on /)).toBeVisible();
  await expect(
    page.getByRole("button", { name: /Copy commit SHA / }),
  ).toBeVisible();
  await selectDarkTheme(page);
  await expectNoAccessibilityViolations(page);
});

test("inline diff composer and collapsible thread reply bar work in light and dark mode", async ({
  page,
}) => {
  await setupMultiFilePull(page, ["src/app.ts", "README.md"]);
  await page.setViewportSize({ width: 1280, height: 900 });
  await page.goto("/team/project/pull/1/files");

  // 1. Thread card starts with a collapsed single-line "Write a reply" input.
  const thread = page.locator("#review-thread-1");
  const replyInput = thread.getByRole("textbox", {
    name: "Reply",
    exact: true,
  });
  await expect(replyInput).toHaveAttribute("placeholder", "Write a reply");
  await expect(
    thread.getByRole("button", { name: "Reply", exact: true }),
  ).toHaveCount(0);

  // Focusing expands the full markdown toolbar and Reply/Cancel actions.
  await replyInput.click();
  await expect(
    thread.getByRole("button", { name: "Reply", exact: true }),
  ).toBeVisible();
  await thread.getByRole("button", { name: "Cancel", exact: true }).click();
  await expect(
    thread.getByRole("button", { name: "Reply", exact: true }),
  ).toHaveCount(0);

  // 2. Selecting a diff line opens the compact GitHub-style inline composer.
  await page
    .locator(
      '.diff-panel [data-column-number="1"][data-line-type="change-addition"]',
    )
    .first()
    .click();
  const composer = page.getByRole("form", {
    name: "Comment on selected lines",
  });
  await expect(composer).toContainText("Add a comment on line R1");
  await expect(
    composer.getByRole("textbox", { name: "Comment", exact: true }),
  ).toHaveAttribute("placeholder", "Leave a comment");
  await composer
    .getByRole("button", { name: "Insert a suggestion", exact: true })
    .click();
  await expect(
    composer.getByRole("textbox", {
      name: "Suggested replacement",
      exact: true,
    }),
  ).toBeVisible();

  await selectTheme(page, "light");
  await expectNoAccessibilityViolations(page);
  await selectDarkTheme(page);
  await expectNoAccessibilityViolations(page);

  await composer.getByRole("button", { name: "Cancel", exact: true }).click();
  await expect(composer).toHaveCount(0);
});

test("keyboard users can scroll either split pane and reveal hidden context", async ({
  page,
}) => {
  await setupMultiFilePull(page, ["file.ts"], {
    withThreadOnFirst: false,
    context: "const title = 'Search';\n" + "\n".repeat(10),
  });
  await page.goto("/team/project/pull/1/files");
  const code = page.locator(".diff-panel [data-code]");
  await expect(code).toHaveCount(2);
  for (const pane of await code.all()) {
    await expect(pane).toHaveAttribute("tabindex", "0");
  }
  const expand = page
    .getByRole("button", { name: "Show last hidden lines" })
    .first();
  await expect(expand).toHaveAttribute("tabindex", "0");
  await expand.press("Enter");
  await expect(code.first()).toContainText("const title");
});

test("review progress filters combine with path search and reflect saved changes", async ({
  page,
}) => {
  await setupMultiFilePull(page, ["src/app.ts", "src/lib.ts", "tests/app.ts"]);
  await page.goto("/team/project/pull/1/files");
  const filters = page.getByRole("group", {
    name: "Filter by review progress",
  });
  const headings = page.locator(".diff-panel h4");
  await expect(page.locator(".diff-line-counts").first()).toHaveText("+1−1");
  await page.getByRole("checkbox", { name: "Viewed src/app.ts" }).click();
  await filters
    .getByRole("button", { name: "Unviewed 2", exact: true })
    .click();
  await expect(headings).toHaveText(["src/lib.ts", "tests/app.ts"]);
  await page
    .getByRole("searchbox", { name: "Filter changed files" })
    .fill("src/");
  await expect(headings).toHaveText(["src/lib.ts"]);
  await filters.getByRole("button", { name: "Viewed 1", exact: true }).click();
  await expect(headings).toHaveText(["src/app.ts"]);
  await page.getByRole("button", { name: "Clear filters" }).click();
  await expect(headings).toHaveCount(3);
  await page
    .getByRole("button", { name: "Review changes", exact: true })
    .click();
  await expect(
    page.getByRole("dialog", { name: "Submit your review" }),
  ).toContainText("1 of 3 files viewed");
});

test("focus mode follows the keyboard and leaves text editors alone", async ({
  page,
}) => {
  await setupMultiFilePull(page, ["one.ts", "two.ts", "three.ts"]);
  await page.goto("/team/project/pull/1/files");
  await page.getByRole("checkbox", { name: "Viewed two.ts" }).click();
  await expect(page.getByText("1 of 3 files viewed")).toBeVisible();
  await page.getByRole("button", { name: "Focus mode" }).click();
  const file = page.locator(".diff-file-heading h4");
  await expect(file).toHaveText("one.ts");
  for (const [key, path] of [
    ["j", "two.ts"],
    ["k", "one.ts"],
    ["u", "three.ts"],
  ]) {
    await page.keyboard.press(key);
    await expect(file).toHaveText(path);
  }
  await page
    .locator(
      '.diff-panel [data-column-number="1"][data-line-type="change-addition"]',
    )
    .first()
    .click();
  const comment = page.getByRole("textbox", { name: "Comment", exact: true });
  await comment.pressSequentially("jku");
  await expect(comment).toHaveValue("jku");
  await expect(file).toHaveText("three.ts");
  await page.getByRole("button", { name: "Focus mode" }).click();
  await expect(page.locator(".diff-panel")).toHaveCount(3);
  await expect(comment).toHaveValue("jku");
});

test("the file header can reveal a conversation again after collapsing the diff", async ({
  page,
}) => {
  await setupMultiFilePull(page, ["src/app.ts", "docs.md"]);
  await page.goto("/team/project/pull/1/files");
  for (let i = 0; i < 2; i++) {
    await page
      .getByRole("button", { name: "Collapse diff for src/app.ts" })
      .click();
    await expect(page.locator("#review-thread-1")).toHaveCount(0);
    await page
      .getByRole("button", { name: "Jump to open conversation in src/app.ts" })
      .click();
    await expect(page.locator("#review-thread-1")).toBeFocused();
  }
});

for (const { view, outdated, more } of [
  { view: "", outdated: false, more: "Load more threads" },
  {
    view: "?threads=unresolved",
    outdated: true,
    more: "Load more outdated conversations",
  },
])
  test(`Files changed reaches older conversations with "${more}"`, async ({
    page,
  }) => {
    const { fixture } = await setupMultiFilePull(page, ["src/app.ts"]);
    await page.route(
      (url) => url.pathname === "/api/repos/team/project/pulls/1/threads",
      (route) => {
        const params = new URL(route.request().url()).searchParams;
        const older = params.get("before") === "2";
        const listed = params.get("outdated") === String(outdated);
        const thread = { ...fixture.threads[0], outdated };
        return route.fulfill({
          json: {
            items: listed ? [{ ...thread, number: older ? 1 : 2 }] : [],
            next: listed && !older ? 2 : null,
          },
        });
      },
    );
    await page.goto(`/team/project/pull/1/files${view}`);
    await expect(page.locator("#review-thread-2")).toBeVisible();
    await page.getByRole("button", { name: more }).click();
    await expect(page.locator("#review-thread-1")).toBeVisible();
  });

test("incremental review finds my earlier review and resumes only the updated PR files", async ({
  page,
}) => {
  const { fixture, changes } = await setupMultiFilePull(page, [
    "src/app.ts",
    "docs/help.md",
    "tests/app.ts",
  ]);
  const old = "1".repeat(40);
  let comparisons = 0;
  await page.route("**/pulls/1/reviews?**", (route) => {
    const mine =
      new URL(route.request().url()).searchParams.get("before") === "50";
    return route.fulfill({
      json: {
        head_oid: fixture.lifecycle.head,
        next: mine ? null : 50,
        items: [
          {
            can_edit: mine,
            commit_oid: mine ? old : fixture.lifecycle.head,
            created_at: 1_700_000_000_000,
          },
        ],
      },
    });
  });
  await page.route("**/project/changes?**", (route) => {
    const params = new URL(route.request().url()).searchParams;
    if (params.get("base") !== old) return route.fallback();
    comparisons++;
    return route.fulfill({
      json: {
        base: old,
        base_tip: old,
        commit: fixture.lifecycle.head,
        changes: [changes[0]],
      },
    });
  });
  await page.goto("/team/project/pull/1/files");
  const panels = page.locator(".diff-panel");
  await expect(panels).toHaveCount(3);
  await page.getByRole("button", { name: "Since my last review" }).click();
  await page.getByRole("button", { name: "Check older reviews" }).click();
  await expect(panels).toHaveCount(1);
  expect(comparisons).toBe(1);
  await expect(
    page.getByRole("button", { name: "Review changes", exact: true }),
  ).toBeHidden();
  await expect(page.getByRole("checkbox", { name: /Viewed src/ })).toHaveCount(
    0,
  );
  await expect(
    page.getByRole("link", { name: /View discussion/ }),
  ).toHaveAttribute("href", /files\?thread=1$/);
  await page.getByRole("button", { name: "Resume review (1)" }).click();
  await expect(
    page.getByRole("button", { name: "Review changes", exact: true }),
  ).toBeVisible();
  await page.getByRole("checkbox", { name: "Viewed src/app.ts" }).click();
  await expect(
    page.getByText("1 of 3 files viewed", { exact: true }),
  ).toBeVisible();
  await page.getByRole("button", { name: "All changes", exact: true }).click();
  await expect(panels).toHaveCount(3);
  await expect(
    page.getByRole("checkbox", { name: "Viewed src/app.ts" }),
  ).toBeChecked();
});

test("incremental review retains the previous visit after refresh and never substitutes a shared ancestor", async ({
  page,
}) => {
  const { fixture, changes } = await setupMultiFilePull(page, [
    "src/app.ts",
    "docs/help.md",
  ]);
  const old = fixture.lifecycle.head;
  await page.goto("/team/project/pull/1/files");
  const visit = page.getByRole("button", {
    name: "Since last visit",
    exact: true,
  });
  await visit.click();
  await expect(page.getByText(/No earlier revision recorded/)).toBeVisible();
  fixture.lifecycle.head = "2".repeat(40);
  await page.reload();
  await expect(page.getByText(/New since last visit/)).toBeVisible();
  await page.reload();
  let attempts = 0;
  await page.route("**/project/changes?**", (route) => {
    const params = new URL(route.request().url()).searchParams;
    if (params.get("base") !== old || params.has("merge_base"))
      return route.fallback();
    if (++attempts === 1)
      return route.fulfill({
        status: 404,
        json: { message: "Commit unavailable" },
      });
    return route.fulfill({
      json: {
        base: old,
        commit: fixture.lifecycle.head,
        changes: [changes[1]],
      },
    });
  });
  await visit.click();
  await expect(page.getByText(/History changed/)).toBeVisible();
  await expect(page.getByText(/Could not compare/)).toBeVisible();
  await expect(page.locator(".diff-panel")).toHaveCount(0);
  await page.getByRole("button", { name: "Try again" }).click();
  await expect(page.locator(".diff-panel h4")).toHaveText("docs/help.md");
});

test("incremental review isolates the selected commit using its first parent", async ({
  page,
}) => {
  const { fixture, changes } = await setupMultiFilePull(page, [
    "src/app.ts",
    "docs/help.md",
  ]);
  await page.route("**/project/changes?**", (route) => {
    const params = new URL(route.request().url()).searchParams;
    if (params.has("merge_base")) return route.fallback();
    expect(params.get("base")).toBe(fixture.pull().base_oid);
    expect(params.get("rev")).toBe(fixture.lifecycle.head);
    return route.fulfill({
      json: {
        base: fixture.pull().base_oid,
        commit: fixture.lifecycle.head,
        changes: [changes[0]],
      },
    });
  });
  await page.goto("/team/project/pull/1/files");
  await page.getByRole("button", { name: "Compare revisions" }).click();
  await page.getByRole("combobox", { name: "Compare from" }).click();
  await page.getByRole("option", { name: /first parent/ }).click();
  await page.getByRole("button", { name: "Compare", exact: true }).click();
  await expect(page.locator(".diff-panel h4")).toHaveText("src/app.ts");
  await page.getByRole("button", { name: "Back to current PR" }).click();
  await expect(page.locator(".diff-panel")).toHaveCount(2);
});

test("change overview groups paths on demand and opens a file beyond the first batch", async ({
  page,
}) => {
  const paths = [
    ...Array.from({ length: 43 }, (_, i) => "src/source-" + i + ".ts"),
    "docs/guide.md",
    "tests/source.test.ts",
    "Cargo.lock",
  ];
  await setupMultiFilePull(page, paths, { withThreadOnFirst: false });
  const reads: string[] = [];
  page.on("request", (request) => {
    if (request.url().includes("/project/changes?")) reads.push(request.url());
  });
  await page.goto("/team/project/pull/1");
  const overview = page.getByRole("button", { name: "Change overview" });
  await expect(overview).toBeVisible();
  expect(reads).toHaveLength(0);
  await overview.click();
  const categories = page.getByRole("group", {
    name: "Filter files by path category",
  });
  await expect(
    categories.getByRole("button", { name: "Source 43" }),
  ).toBeVisible();
  await categories.getByRole("button", { name: "Tests 1" }).click();
  await expect(page.getByRole("link", { name: /docs\/guide.md/ })).toHaveCount(
    0,
  );
  expect(reads).toHaveLength(1);
  await page.getByRole("link", { name: /tests\/source.test.ts/ }).click();
  await expect(page).toHaveURL(/\/files#changed-file-/);
  await expect(
    page.locator('[data-change-path="tests/source.test.ts"]'),
  ).toBeFocused();
  await expect(
    page.getByRole("treeitem", { name: "source.test.ts" }),
  ).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("j");
  await expect(
    page.locator('[data-change-path="tests/source.test.ts"]'),
  ).not.toBeFocused();
  await expect(
    page.locator('[data-change-path="Cargo.lock"]'),
  ).toBeInViewport();
});

test("Modified includes mode and type changes counted in the breakdown", async ({
  page,
}) => {
  const { changes } = await setupMultiFilePull(
    page,
    ["publish.sh", "added.md", "current.md", "old.md"],
    { withThreadOnFirst: false },
  );
  changes[0].kind = "ModeChanged";
  changes[2].kind = "TypeChanged";
  await page.goto("/team/project/pull/1/files");
  await page.getByRole("button", { name: "2 modified" }).click();
  await expect(page.locator(".diff-panel h4")).toHaveText([
    "publish.sh",
    "current.md",
  ]);
  await expect(page.getByText("Mode changed", { exact: true })).toBeVisible();
  await expect(page.getByText("Type changed", { exact: true })).toBeVisible();
});

test("change types, extensions and open conversations narrow the same review set", async ({
  page,
}) => {
  await setupMultiFilePull(page, [
    "src/app.ts",
    "guide.md",
    "src/lib.TS",
    "README",
  ]);
  await page.goto("/team/project/pull/1/files");
  const headings = page.locator(".diff-panel h4");
  const filters = page.getByRole("button", {
    name: "Filter by file type or conversation",
  });
  await page.getByRole("button", { name: "2 modified" }).click();
  await expect(headings).toHaveText(["src/app.ts", "src/lib.TS"]);
  await filters.click();
  const menu = page.getByRole("dialog", { name: "File filters" });
  await menu.getByRole("checkbox", { name: ".ts" }).click();
  await menu.getByRole("checkbox", { name: "Open conversations only" }).click();
  await page.keyboard.press("Escape");
  await expect(headings).toHaveText(["src/app.ts"]);
  await page.getByRole("button", { name: "1 deleted" }).click();
  await expect(
    page.getByText("No changed files match these filters."),
  ).toBeVisible();
  await page.getByRole("button", { name: "Clear filters" }).click();
  await expect(headings).toHaveCount(4);
  await filters.click();
  await menu.getByRole("checkbox", { name: "No extension" }).click();
  await menu.getByRole("checkbox", { name: ".md" }).click();
  await page.keyboard.press("Escape");
  await expect(headings).toHaveText(["guide.md", "README"]);
  await page.getByRole("button", { name: "Focus mode" }).click();
  await page.keyboard.press("j");
  await expect(headings).toHaveText(["README"]);
});

test("edit navigation targets changed lines on either side and respects whitespace settings", async ({
  page,
}) => {
  await setupMultiFilePull(page, ["engine.ts"], { withThreadOnFirst: false });
  await page.route("**/api/repos/team/project/diff?**", async (route) => {
    const data = {
      oid: "a".repeat(40),
      mode: "100644",
      classification: "OrdinaryGit",
      text_truncated: false,
    };
    await route.fulfill({
      json: {
        path: "engine.ts",
        old: { ...data, text: "removed\nkeep\nspace\nend\nreturn value;\n" },
        new: {
          ...data,
          oid: "b".repeat(40),
          text: "keep\n  space\nend\nconst value = 1;\nadded\n",
        },
      },
    });
  });
  await page.goto("/team/project/pull/1/files");
  const jump = page.getByRole("button", { name: "Jump to edit" });
  await expect(jump).toHaveText("3 edits");
  await jump.click();
  await page.getByRole("button", { name: /Old L1.*removed/ }).click();
  await expect(jump).toHaveText("1 of 3");
  await page.getByRole("button", { name: "Next edit" }).click();
  await expect(jump).toHaveText("2 of 3");
  await page.getByRole("button", { name: "Diff settings" }).click();
  await page.getByRole("button", { name: "Unified", exact: true }).click();
  await page.getByRole("checkbox", { name: "Hide whitespace" }).click();
  await page.getByRole("checkbox", { name: "Wrap long lines" }).click();
  await page.keyboard.press("Escape");
  await expect(jump).toHaveText("2 edits");
  await jump.click();
  await page.getByRole("button", { name: /L4.*const value/ }).click();
  await expect(jump).toHaveText("2 of 2");
  await page.getByRole("button", { name: "Previous edit" }).click();
  await expect(jump).toHaveText("1 of 2");
  await selectDarkTheme(page);
  await expectNoAccessibilityViolations(page);
  await page.reload();
  await page.getByRole("button", { name: "Diff settings" }).click();
  await expect(
    page.getByRole("checkbox", { name: "Wrap long lines" }),
  ).toBeChecked();
});
