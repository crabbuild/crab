import { chooseSelectOption } from "../select";
import { expect, test } from "@playwright/test";
import { mockPullRequest } from "./fixture";
import {
  expectNoAccessibilityViolations,
  selectDarkTheme,
  selectTheme,
} from "../accessibility";

test("pull creation and review navigation preserve GitHub-style controls", async ({
  page,
}) => {
  const { react } = await mockPullRequest(page);
  await page.goto("/team/project/pulls");
  await expect(
    page.getByRole("link", { name: "Improve the README", exact: true }),
  ).toBeVisible();
  await expectNoAccessibilityViolations(page);
  await selectDarkTheme(page);
  const search = page.getByRole("search", { name: "Search pulls" });
  await search.getByRole("combobox").fill("missing workflow");
  await search.getByRole("button", { name: "Search", exact: true }).click();
  await expect(page).toHaveURL(/q=missing\+workflow/);
  await expect(
    page.getByRole("heading", {
      name: "No pulls match “missing workflow”",
    }),
  ).toBeVisible();
  await expect(
    page.getByRole("heading", { name: "0 results", exact: true }),
  ).toBeVisible();
  await search.getByRole("button", { name: "Clear", exact: true }).click();
  await expect(page).not.toHaveURL(/q=/);
  await expect(
    page.getByRole("link", { name: "Improve the README", exact: true }),
  ).toBeVisible();
  await page
    .getByRole("button", { name: "New pull request", exact: true })
    .click();
  await expect(
    page.getByRole("heading", { name: "Compare changes" }),
  ).toBeVisible();
  await expectNoAccessibilityViolations(page);
  await expect(page.getByLabel("base:")).toHaveText("main");
  await expect(page.getByLabel("compare:")).toHaveText("feature/docs");
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Document the feature");
  const pullForm = page.getByRole("form", { name: "Create discussion" });
  const description = pullForm.getByRole("textbox", {
    name: "Description",
    exact: true,
  });
  await description.fill("This explains the new behavior.");
  await description.evaluate((input: HTMLTextAreaElement) =>
    input.setSelectionRange(18, 30),
  );
  await pullForm
    .getByRole("button", { name: "Add bold text", exact: true })
    .click();
  await expect(description).toHaveValue("This explains the **new behavior**.");
  await pullForm.getByRole("tab", { name: "Preview", exact: true }).click();
  await expect(
    pullForm.getByRole("tabpanel", { name: "Preview", exact: true }),
  ).toContainText("This explains the new behavior.");
  await page
    .getByRole("button", { name: "Create pull request", exact: true })
    .click();
  await expect(page).toHaveURL(/\/pull\/2$/);
  await expect(
    page.getByRole("heading", { name: /Document the feature #2/ }),
  ).toBeVisible();
  await expect(page.locator(".pull-summary")).toContainText(
    "feature/docs into main",
  );
  await react(page.locator(".pull-conversation > article.discussion-card"));
  await page.reload();
  await expect(
    page
      .locator(".pull-conversation > article.discussion-card")
      .getByRole("button", { name: "Heart: 1 reaction", exact: true }),
  ).toHaveAttribute("aria-pressed", "true");
  await expect(page.locator(".timing")).toHaveCount(0);
  await expect(page.locator(".timing-widget")).toHaveCount(0);
  const mergePosition = await page.locator(".pull-merge-note").boundingBox();
  const commentPosition = await page
    .locator(".pull-comment-form")
    .boundingBox();
  expect(mergePosition!.y + mergePosition!.height).toBeLessThan(
    commentPosition!.y,
  );
  await page.goto("/team/project/pull/2?powerbar=1");
  for (const component of ["Pull request", "Conversation"]) {
    const timing = page.locator(
      `[data-slot="collapsible"][aria-label="${component} request timing"]`,
    );
    await expect(
      timing.getByRole("button", { name: new RegExp(component) }),
    ).toContainText(/\d+\.\d ms/);
    await expect(timing.locator("..")).toHaveClass("timing-widget");
    await timing.getByRole("button", { name: new RegExp(component) }).click();
    await expect(timing.locator("code").first()).toContainText(
      "/api/repos/team/project/pulls/2",
    );
  }
  await expect(
    page.locator(
      '[data-slot="collapsible"][aria-label="Pull request request timing"]',
    ),
  ).toContainText("handler;dur=12.5");
  const pullWidget = page.getByRole("group", {
    name: "Pull request request widget",
    exact: true,
  });
  await expect(
    pullWidget.getByRole("heading", { name: /Document the feature #2/ }),
  ).toBeVisible();
  await expect(pullWidget.locator(".pull-merge-note")).toBeVisible();
  await expect(
    pullWidget.getByRole("textbox", { name: "Comment", exact: true }),
  ).toBeVisible();
  const widgetBounds = (await pullWidget.boundingBox())!;
  const mergeBounds = (await pullWidget
    .locator(".pull-merge-note")
    .boundingBox())!;
  expect(mergeBounds.y + mergeBounds.height).toBeLessThanOrEqual(
    widgetBounds.y + widgetBounds.height,
  );
  await expect(page.locator(".pull-merge-note")).toContainText(
    "main is protected",
  );
  await expect(page.locator(".pull-merge-note")).toContainText(
    "1 more approving review is required",
  );
  await expect(page.locator(".required-checks")).toContainText(
    "Required checks are waiting",
  );
  await expect(page.locator(".required-checks")).toContainText(
    "Expected — Waiting for status to be reported.",
  );
  await expect(
    page.getByRole("button", { name: "Merge pull request", exact: true }),
  ).toHaveCount(0);
  await expectNoAccessibilityViolations(page);

  await page.getByRole("link", { name: "Checks", exact: true }).click();
  await expect(page).toHaveURL(/powerbar=1/);
  await page.goto(page.url().replace("?powerbar=1", "?powerbar=0"));
  await expect(page.locator(".timing")).toHaveCount(0);
  await expect(page.getByRole("heading", { name: "ci/test" })).toBeVisible();
  await expect(page.locator(".check-run-content")).toContainText(
    "The required test suite passed.",
  );
  await expect(page.locator(".check-annotations")).toContainText(
    "src/lib.rs:42–44",
  );
  await page.getByText("Build and test", { exact: true }).click();
  await expect(page.locator(".check-steps pre")).toContainText(
    "<script>alert(1)</script>",
  );
  await expect(page.locator(".check-steps script")).toHaveCount(0);
  await expectNoAccessibilityViolations(page);

  await page
    .getByRole("navigation", { name: "Pull request" })
    .getByRole("link", { name: "Commits", exact: true })
    .click();
  await expect(
    page.getByRole("link", { name: "Document remote browsing", exact: true }),
  ).toBeVisible();
  await expect(page.locator(".pull-commits .commit-list")).toContainText(
    "Alice committed",
  );
  await expect(page.locator(".pull-commits .commit-list")).not.toContainText(
    "Explain the workflow",
  );
  await expectNoAccessibilityViolations(page);
});

for (const { address, missing, replacement } of [
  {
    address: "missing...feature%2Fdocs",
    missing: "base:",
    replacement: "refs/heads/main",
  },
  {
    address: "main...missing",
    missing: "compare:",
    replacement: "refs/heads/feature/docs",
  },
]) {
  test(`an unavailable ${missing.slice(0, -1)} branch needs an explicit replacement`, async ({
    page,
  }) => {
    await mockPullRequest(page);
    await page.goto(`/team/project/compare/${address}`);

    await expect(
      page.getByRole("heading", {
        name: "A branch in this comparison is unavailable",
      }),
    ).toBeVisible();
    const selector = page.getByLabel(missing);
    await expect(selector).toHaveText("Choose a branch");
    await expect(
      page.getByRole("button", { name: "Create pull request", exact: true }),
    ).toHaveCount(0);

    await chooseSelectOption(selector, replacement);
    await expect(
      page.getByText("1 changed file", { exact: true }),
    ).toBeVisible();
  });
}

test("recent pushes open the matching repository or fork comparison", async ({
  page,
}) => {
  const { lifecycle } = await mockPullRequest(page);
  await page.route(/\/pulls\/recent-pushes(?:\?|$)/, (route) =>
    route.fulfill({
      json: {
        base_ref: "refs/heads/main",
        items: [{ name: "refs/heads/feature/docs", oid: lifecycle.head }],
      },
    }),
  );
  await page.goto("/team/project/pulls");
  const shortcut = page.getByRole("link", {
    name: "Compare & pull request for feature/docs",
  });
  await expect(shortcut).toHaveAttribute(
    "href",
    `/team/project/compare/main...feature%2Fdocs?repository_id=${lifecycle.repositoryId}`,
  );
  lifecycle.forkedFrom = {
    id: "00000000-0000-4000-8000-000000000073",
    owner: "team",
    name: "upstream",
  };
  await page.reload();
  await expect(shortcut).toHaveAttribute(
    "href",
    `/team/project/fork-compare/feature%2Fdocs?repository_id=${lifecycle.repositoryId}`,
  );
});

test("compare across forks preserves the draft and submits the selected fork commit", async ({
  page,
}) => {
  const { lifecycle } = await mockPullRequest(page);
  lifecycle.organizationId = "00000000-0000-4000-8000-000000000070";
  const fork = {
    id: "00000000-0000-4000-8000-000000000071",
    owner: "alex",
    name: "project",
    owned: true,
  };
  const base = "a".repeat(40);
  const head = "e".repeat(40);
  await page.route("**/api/repos/team/project/pulls/head-forks*", (route) => {
    const query = new URL(route.request().url()).searchParams.get("q");
    return route.fulfill({
      json: { items: query === "missing" ? [] : [fork], truncated: false },
    });
  });
  await page.route("**/api/repos/alex/project/refs", (route) => {
    expect(route.request().headers()["x-crab-repository-id"]).toBe(fork.id);
    return route.fulfill({
      json: {
        head: { name: "refs/heads/main", oid: base },
        refs: [
          { name: "refs/heads/main", oid: base },
          { name: "refs/heads/feature/docs", oid: head },
        ],
        generation: 3,
      },
    });
  });
  await page.route("**/api/repos/alex/project/changes?*", (route) => {
    expect(route.request().headers()["x-crab-repository-id"]).toBe(fork.id);
    const query = new URL(route.request().url()).searchParams;
    expect(query.get("upstream")).toBe(lifecycle.repositoryId);
    expect(query.get("base")).toBe("refs/heads/main");
    const commit = query.get("rev") === "refs/heads/main" ? base : head;
    return route.fulfill({
      json: { base, base_tip: base, commit, generation: 3, changes: [] },
    });
  });
  let submission: unknown;
  await page.route(/\/api\/repos\/team\/project\/pulls(?:\?|$)/, (route) => {
    if (route.request().method() !== "POST") return route.fallback();
    expect(route.request().headers()["x-crab-repository-id"]).toBe(
      lifecycle.repositoryId,
    );
    submission = route.request().postDataJSON();
    return route.fulfill({ status: 201, json: { number: 2 } });
  });
  await page.goto("/team/project/compare");
  const title = page.getByRole("textbox", { name: "Title", exact: true });
  const description = page.getByRole("textbox", {
    name: "Description",
    exact: true,
  });
  await title.fill("Compare from a personal fork");
  await description.fill("Keep this draft while switching sources.");
  await page.getByRole("button", { name: "Compare across forks" }).click();
  const picker = page.getByRole("dialog", { name: "Head repository" });
  await expectNoAccessibilityViolations(page);
  await picker.getByLabel("Search forks").fill("missing");
  await expect(
    picker.getByText("No writable forks match your search."),
  ).toBeVisible();
  await picker.getByLabel("Search forks").fill("project");
  await picker.getByRole("button", { name: "project (your fork)" }).click();
  await expect(
    page.getByText("The head branch has no commits to propose."),
  ).toBeVisible();
  await chooseSelectOption(
    page.getByLabel("Fork branch"),
    "refs/heads/feature/docs",
  );
  await page.getByRole("button", { name: "project (your fork)" }).click();
  await picker.getByRole("button", { name: "Use upstream repository" }).click();
  await expect(page.getByLabel("compare:")).toHaveText("feature/docs");
  await page.getByRole("button", { name: "Compare across forks" }).click();
  await picker.getByRole("button", { name: "project (your fork)" }).click();
  await expect(page.getByLabel("Fork branch")).toContainText("feature/docs");
  await expect(title).toHaveValue("Compare from a personal fork");
  await expect(description).toHaveValue(
    "Keep this draft while switching sources.",
  );
  await page
    .getByRole("button", { name: "Create pull request", exact: true })
    .click();
  await expect(page).toHaveURL(/\/team\/project\/pull\/2$/);
  expect(submission).toMatchObject({
    head_repository: fork.id,
    head_ref: "refs/heads/feature/docs",
    base_ref: "refs/heads/main",
    expected: { base_oid: base, head_oid: head },
  });
});

test("a late pull request template preserves what the author typed", async ({
  page,
}) => {
  const fixture = await mockPullRequest(page);
  let showTemplate = () => {};
  const pending = new Promise<void>((resolve) => {
    showTemplate = resolve;
  });
  await page.route(/\/pulls\/templates(?:\?|$)/, async (route) => {
    await pending;
    await route.fulfill({
      json: {
        default: {
          file: "pull_request_template.md",
          path: ".github/pull_request_template.md",
          body: "## Review checklist",
        },
        items: [],
        truncated: false,
        source: null,
      },
    });
  });
  await page.goto("/team/project/compare/main...feature%2Fdocs");
  const description = page.getByRole("textbox", {
    name: "Description",
    exact: true,
  });
  try {
    await page
      .getByRole("textbox", { name: "Title", exact: true })
      .fill("Keep my draft");
    await expect(
      page.getByText("Loading pull request templates…"),
    ).toBeVisible();
    await description.fill("An author already wrote this.");
  } finally {
    showTemplate();
  }
  await expect(page.getByLabel("Pull request template")).toHaveText(
    "Default template",
  );
  await expect(description).toHaveValue("An author already wrote this.");
  await page
    .getByRole("button", { name: "Create pull request", exact: true })
    .click();
  await expect(page).toHaveURL(/\/pull\/2$/);
  expect(fixture.pullSubmissions[0].body).toBe("An author already wrote this.");
});

test("a concurrent pull creation links to the winner and preserves the draft", async ({
  page,
}) => {
  await mockPullRequest(page);
  await page.route(/\/api\/repos\/team\/project\/pulls(?:\?|$)/, (route) => {
    if (route.request().method() !== "POST") return route.fallback();
    return route.fulfill({
      status: 409,
      headers: { "X-Crab-Write-Outcome": "rejected" },
      json: {
        error: {
          code: "open_pull_exists",
          message: "A pull request is already open for these branches",
          pull_number: 1,
        },
      },
    });
  });
  await page.goto("/team/project/compare/main...feature%2Fdocs");
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("My proposed review");
  const description = page.getByRole("textbox", {
    name: "Description",
    exact: true,
  });
  await description.fill("Keep this draft.");
  await page
    .getByRole("button", { name: "Create pull request", exact: true })
    .click();
  await expect(
    page.getByRole("link", { name: "View pull request #1" }),
  ).toHaveAttribute("href", /\/team\/project\/pull\/1\?repository_id=/);
  await expect(description).toHaveValue("Keep this draft.");
  await expect(
    page.getByRole("button", { name: "Retry original submission" }),
  ).toHaveCount(0);
});

test("a rejected stale comparison reloads before submitting a fresh pull request", async ({
  page,
}) => {
  const fixture = await mockPullRequest(page);
  await page.goto("/team/project/compare/main...feature%2Fdocs");
  const title = page.getByRole("textbox", { name: "Title", exact: true });
  const description = page.getByRole("textbox", {
    name: "Description",
    exact: true,
  });
  const submit = page.getByRole("button", {
    name: "Create pull request",
    exact: true,
  });
  await title.fill("Keep this draft");
  await description.fill("Discuss the current branch.");
  await expect(submit).toBeEnabled();

  const { base_oid, head_oid } = fixture.pull();
  fixture.lifecycle.head = "e".repeat(40);
  await submit.click();
  await expect(page.getByRole("alert")).toContainText("A branch moved");
  await expect(submit).toBeDisabled();
  await page
    .getByRole("button", { name: "Review inputs", exact: true })
    .click();
  await expect(title).toHaveValue("Keep this draft");
  await expect(description).toHaveValue("Discuss the current branch.");
  const reviewedComparison = page.getByRole("button", {
    name: "Use reviewed comparison",
    exact: true,
  });
  await expect(reviewedComparison).toBeVisible();
  await expect(submit).toBeDisabled();
  await expect(
    page.getByText("The head branch has no commits to propose."),
  ).toHaveCount(0);
  await reviewedComparison.click();
  await submit.click();

  await expect(page).toHaveURL(/\/pull\/2$/);
  const [initial, retried] = fixture.pullSubmissions;
  expect(fixture.pullSubmissions).toHaveLength(2);
  expect(initial.expected).toEqual({ base_oid, head_oid });
  expect(retried).toEqual({
    ...initial,
    request_id: retried.request_id,
    expected: { base_oid, head_oid: fixture.lifecycle.head },
  });
  expect(retried.request_id).not.toBe(initial.request_id);
});

test("closing diff settings preserves a newer review thread focus", async ({
  page,
}) => {
  await page.clock.install();
  await mockPullRequest(page);
  await page.goto("/team/project/pull/1/files");
  const settings = page.getByRole("button", { name: "Diff settings" });
  await settings.click();
  const hideViewed = page.getByRole("checkbox", { name: "Hide viewed" });
  await expect(hideViewed).toBeVisible();
  // Navigate after the popover unmounts, before Radix restores trigger focus.
  await page.clock.pauseAt(
    await page.evaluate(() => new Date(Date.now() + 100).toISOString()),
  );
  await page.keyboard.press("Escape");
  await expect(hideViewed).toHaveCount(0);
  await page.getByRole("button", { name: "Previous unresolved" }).click();
  const thread = page.locator("#review-thread-1");
  await expect(thread).toBeFocused();
  await page.clock.runFor(1);
  await expect(thread).toBeFocused();
});

test("viewed files survive reload and clear when the file changes", async ({
  page,
}) => {
  const fixture = await mockPullRequest(page);
  const path = "1".repeat(64);
  let revision = "2".repeat(64);
  let saved = { version: 0, files: {} as Record<string, string> };
  const after = "0".repeat(64);
  let expirePage = false;
  await page.route("**/api/repos/team/project/changes?**", (route) => {
    const { base_oid, head_oid } = fixture.pull();
    return route.fulfill({
      json: {
        base: fixture.mergeBase,
        base_tip: base_oid,
        commit: head_oid,
        changes: [
          {
            path: "README.md",
            path_hex: "524541444d452e6d64",
            kind: "Modified",
            old: null,
            new: null,
            view_id: path + revision,
          },
        ],
      },
    });
  });
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/pulls/1/viewed",
    (route) => {
      if (route.request().method() === "PUT") {
        expect(route.request().postDataJSON()).toEqual({
          version: saved.version,
          file: path + revision,
          viewed: true,
        });
        saved = { version: saved.version + 1, files: { [path]: revision } };
        return route.fulfill({ json: { version: saved.version } });
      }
      const query = new URL(route.request().url()).searchParams;
      if (saved.version && !query.has("after")) {
        return route.fulfill({
          json: { version: saved.version, files: {}, next: after },
        });
      }
      if (query.has("after")) {
        expect(query.get("after")).toBe(after);
        expect(query.get("version")).toBe(String(saved.version));
        if (expirePage) {
          expirePage = false;
          return route.fulfill({
            status: 409,
            json: {
              error: {
                message: "This list changed; reload from the first page",
              },
            },
          });
        }
      }
      return route.fulfill({ json: { ...saved, next: null } });
    },
  );
  await page.goto("/team/project/pull/1/files");
  const viewed = page.getByRole("checkbox", { name: "Viewed README.md" });
  await expect(viewed).toBeVisible();
  await expect(viewed).not.toBeChecked();
  // The box follows the saved state, so wait for the write rather than check().
  await viewed.click();
  await expect(viewed).toBeChecked();
  await expect(page.getByText("1 of 1 files viewed")).toBeVisible();
  await expect(
    page.getByRole("progressbar", { name: "Files viewed" }),
  ).toHaveAttribute("aria-valuenow", "1");
  const filter = page.getByRole("searchbox", { name: "Filter changed files" });
  await filter.fill("README");
  await page
    .getByRole("button", { name: "Diff settings", exact: true })
    .click();
  const hideViewed = page.getByRole("checkbox", { name: "Hide viewed" });
  await hideViewed.check();
  await page.keyboard.press("Escape");
  await expect(
    page.getByText("No changed files match these filters."),
  ).toBeVisible();
  await expect(page.locator(".diff-panel")).toHaveCount(0);
  await page
    .getByRole("button", { name: "Previous unresolved", exact: true })
    .click();
  await expect(page.locator("#review-thread-1")).toBeFocused();
  await page
    .getByRole("button", { name: "Diff settings", exact: true })
    .click();
  await expect(hideViewed).toBeChecked();
  await page.keyboard.press("Escape");
  await expect(filter).toHaveValue("README");
  await page.setViewportSize({ width: 390, height: 844 });
  await filter.fill("missing");
  await expect(page.getByText("0 of 1 files shown")).toBeVisible();
  await page.getByRole("button", { name: "Clear filters" }).click();
  await page
    .getByRole("button", { name: "Diff settings", exact: true })
    .click();
  await expect(hideViewed).not.toBeChecked();
  await page.keyboard.press("Escape");
  await expect(viewed).toBeChecked();
  expirePage = true;
  await page.reload();
  await expect(page.getByRole("alert")).toHaveText(/This list changed/);
  await expect(viewed).toHaveCount(0);
  await page.getByRole("button", { name: "Reload viewed files" }).click();
  await expect(viewed).toBeChecked();
  revision = "3".repeat(64);
  fixture.lifecycle.head = "e".repeat(40);
  await page.reload();
  await expect(viewed).not.toBeChecked();
  await expect(page.getByText("0 of 1 files viewed")).toBeVisible();
  await expect(
    page.getByRole("progressbar", { name: "Files viewed" }),
  ).toHaveAttribute("aria-valuenow", "0");
});

test("pending review comments survive reload and retry the same submission", async ({
  page,
}) => {
  const fixture = await mockPullRequest(page);
  const resource = "/api/repos/team/project/pulls/1/pending-review";
  const comments: Record<string, unknown>[] = [];
  let version: string | null = null;
  const submissions: object[] = [];
  await page.route(
    (url) => url.pathname === resource,
    (route) => {
      if (route.request().method() === "PUT") {
        const input = route.request().postDataJSON();
        expect(input.expected).toBe(version);
        expect(input.edit.action).toBe("save");
        expect(input.edit.comment).toMatchObject({
          base_oid: fixture.mergeBase,
          head_oid: fixture.pull().head_oid,
          path_hex: "524541444d452e6d64",
          side: "new",
          start_line: 1,
          end_line: 1,
        });
        version = input.request_id;
        const next = {
          ...input.edit.comment,
          id: input.edit.replace ?? input.request_id,
          path: "README.md",
        };
        if (input.edit.replace) {
          expect(input.edit.replace).toBe(comments[0].id);
          comments[0] = next;
        } else {
          comments.push(next);
        }
      }
      return route.fulfill({ json: { version, comments } });
    },
  );
  await page.route(
    (url) => url.pathname === `${resource}/submit`,
    (route) => {
      const input = route.request().postDataJSON();
      submissions.push(input);
      if (submissions.length === 1) {
        expect(input).toMatchObject({
          expected: version,
          body: "",
          state: "commented",
        });
        expect(comments[0].body).toBe("Edited private comment");
        version = input.request_id;
        comments.length = 0;
        return route.abort("failed");
      }
      expect(input).toEqual(submissions[0]);
      return route.fulfill({ json: { review: 1, threads: [2] } });
    },
  );
  await page.goto("/team/project/pull/1/files");
  await page
    .locator(
      '.diff-panel [data-column-number="1"][data-line-type="change-addition"]',
    )
    .click();
  const inline = page.getByRole("form", { name: "Comment on selected lines" });
  await inline
    .getByRole("textbox", { name: "Comment", exact: true })
    .fill("Private draft comment");
  await inline.getByRole("button", { name: "Add to review" }).click();
  const pending = page.getByRole("region", { name: "Pending review comments" });
  await expect(pending.getByText("Private draft comment")).toBeVisible();
  await expect(
    page.locator(".diff-panel .review-thread-card"),
  ).not.toContainText("Private draft comment");
  await page.reload();
  await expect(pending.getByText("Private draft comment")).toBeVisible();
  await pending.getByRole("button", { name: "Edit", exact: true }).click();
  await pending
    .getByRole("textbox", { name: "Pending comment", exact: true })
    .fill("Edited private comment");
  await pending.getByRole("button", { name: "Save comment" }).click();
  await expect(pending.getByText("Edited private comment")).toBeVisible();

  await page
    .getByRole("button", { name: "Review changes", exact: true })
    .click();
  await page
    .getByRole("button", { name: "Submit review", exact: true })
    .click();
  await expect(
    page.getByText("The response was lost.", { exact: false }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Retry review submission" }).click();
  await expect(page).toHaveURL(/\/pull\/1$/);
  await page.getByRole("link", { name: "Files changed" }).click();
  await expect(pending).toHaveCount(0);
  expect(submissions).toHaveLength(2);
});

test("hide whitespace remembers the pull and can reveal a suppressed review anchor", async ({
  page,
}) => {
  const fixture = await mockPullRequest(page);
  const middle = Array.from(
    { length: 7 },
    (_, index) => `stable line ${index}\n`,
  ).join("");
  const content = (oid: string, text: string) => ({
    oid,
    text,
    size: text.length,
    mode: "100644",
    classification: "OrdinaryGit",
    text_truncated: false,
  });
  await page.route("**/api/repos/team/project/diff?**", (route) =>
    route.fulfill({
      json: {
        base: fixture.mergeBase,
        commit: fixture.pull().head_oid,
        path: "README.md",
        old: content("c".repeat(40), `let value = 1;\n${middle}old result\n`),
        new: content("d".repeat(40), `let value=1;\n${middle}new result\n`),
      },
    }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/pulls/2",
    (route) =>
      route.fulfill({
        json: {
          ...fixture.pull(),
          number: 2,
          title: "Another pull with the same commits",
        },
      }),
  );
  await page.goto("/team/project/pull/1/files");
  await page
    .getByRole("button", { name: "Diff settings", exact: true })
    .click();
  const whitespace = page.getByRole("checkbox", {
    name: "Hide whitespace",
    exact: true,
  });
  const formattingLine = page.locator(
    '.diff-panel [data-column-number="1"][data-line-type="change-addition"]',
  );
  const substantiveLine = page.locator(
    '.diff-panel [data-column-number="9"][data-line-type="change-addition"]',
  );
  await expect(formattingLine).toBeVisible();
  await whitespace.check();
  await page.keyboard.press("Escape");
  await expect(formattingLine).toHaveCount(0);
  await expect(substantiveLine).toBeVisible();
  await substantiveLine.click();
  const composer = page.getByRole("form", {
    name: "Comment on selected lines",
  });
  await expect(composer).toContainText("README.md");
  await expect(composer).toContainText("9");
  await page.reload();
  await page
    .getByRole("button", { name: "Diff settings", exact: true })
    .click();
  await expect(whitespace).toBeChecked();
  await page.keyboard.press("Escape");
  await expect(substantiveLine).toBeVisible();
  await expect(formattingLine).toHaveCount(0);
  await page
    .getByRole("button", { name: "Previous unresolved", exact: true })
    .click();
  await expect(
    page.getByText("Showing whitespace for the selected review comment."),
  ).toBeVisible();
  await expect(page.locator("#review-thread-1")).toBeFocused();
  await expect(formattingLine).toBeVisible();
  await page
    .getByRole("button", { name: "Diff settings", exact: true })
    .click();
  await expect(whitespace).toBeChecked();
  await page.keyboard.press("Escape");
  await page.goto("/team/project/pull/2/files");
  await expect(
    page.getByRole("heading", { name: /Another pull with the same commits/ }),
  ).toBeVisible();
  await page
    .getByRole("button", { name: "Diff settings", exact: true })
    .click();
  await expect(whitespace).not.toBeChecked();
  await page.keyboard.press("Escape");
  await expect(formattingLine).toBeVisible();
});

test("a selected suggestion batch recovers its original commit after reload", async ({
  page,
}) => {
  const fixture = await mockPullRequest(page);
  let account = "writer";
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        mode: "oidc",
        user: {
          issuer: "https://accounts.example",
          subject: account,
          name: account,
        },
        csrf: "session-token",
      },
    }),
  );
  fixture.threads.push({
    ...fixture.threads[0],
    number: 2,
    body: "Another suggestion",
    suggested_text: "Replace line two",
    start_line: 2,
    end_line: 2,
  });
  await page.route("**/api/repos/team/project/diff?**", (route) =>
    route.fulfill({
      json: {
        base: fixture.mergeBase,
        commit: fixture.pull().head_oid,
        path: "README.md",
        old: {
          oid: "c".repeat(40),
          size: 24,
          mode: "100644",
          classification: "OrdinaryGit",
          text: "Old line 1\nOld line 2\n",
        },
        new: {
          oid: "d".repeat(40),
          size: 24,
          mode: "100644",
          classification: "OrdinaryGit",
          text: "New line 1\nNew line 2\n",
        },
      },
    }),
  );
  const oldHead = fixture.pull().head_oid;
  const commit = "d".repeat(40);
  let original: unknown;
  let commits = 0;
  let attempts = 0;
  await page.route(
    (url) => url.pathname.endsWith("/pulls/1/suggestions"),
    (route) => {
      const input: unknown = route.request().postDataJSON();
      expect(route.request().headers()["x-crab-repository-id"]).toBe(
        fixture.lifecycle.repositoryId,
      );
      attempts += 1;
      if (attempts === 1) {
        expect(input).toEqual({
          request_id: expect.stringMatching(
            /^[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/,
          ),
          expected_head: oldHead,
          message: "Polish the reviewed files",
          threads: [
            { number: 1, version: 1 },
            { number: 2, version: 1 },
          ],
        });
        original = input;
        commits += 1;
        fixture.lifecycle.head = commit;
        for (const thread of fixture.threads) thread.outdated = true;
        return route.abort("failed");
      }
      expect(input).toEqual(original);
      return route.fulfill({ json: { commit } });
    },
  );
  await page.goto("/team/project/pull/1/files");
  await page
    .getByRole("checkbox", { name: "Select suggestion from thread #1" })
    .check();
  await page
    .getByRole("checkbox", { name: "Select suggestion from thread #2" })
    .check();
  await page
    .getByRole("button", { name: "Commit suggestions (2)", exact: true })
    .click();
  const commitDialog = page.getByRole("dialog", {
    name: "Commit 2 suggestions",
  });
  await expect(commitDialog).toContainText("team/project");
  await commitDialog
    .getByLabel("Commit message")
    .fill("Polish the reviewed files");
  await commitDialog.getByRole("button", { name: "Commit changes" }).click();
  await expect(
    commitDialog.getByRole("button", { name: "Retry suggestion commit" }),
  ).toBeEnabled();

  const resume = page.getByRole("button", { name: "Resume suggestion commit" });
  account = "another-writer";
  await page.reload();
  await expect(
    page.getByRole("heading", { name: /Improve the README/ }),
  ).toBeVisible();
  await expect(resume).toHaveCount(0);
  expect(attempts).toBe(1);

  account = "writer";
  fixture.lifecycle.branchesAvailable = false;
  await page.reload();
  await expect(resume).toBeVisible();
  await resume.click();
  await expect(commitDialog.getByLabel("Commit message")).toHaveValue(
    "Polish the reviewed files",
  );
  await commitDialog
    .getByRole("button", { name: "Retry suggestion commit" })
    .click();
  await expect(page.getByText("Committed suggestions in")).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Commit suggestions", exact: false }),
  ).toHaveCount(0);
  expect(commits).toBe(1);
  expect(attempts).toBe(2);
  await page.reload();
  await expect(
    page.getByRole("heading", { name: /Improve the README/ }),
  ).toBeVisible();
  await expect(resume).toHaveCount(0);
});

test("review conversations and ambiguous merge recovery preserve the pull workflow", async ({
  page,
}) => {
  test.setTimeout(60_000);
  const { react, reactionWrites, lifecycle } = await mockPullRequest(page);
  await page.goto("/team/project/compare/main...feature%2Fdocs");
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Document the feature");
  await page
    .getByRole("textbox", { name: "Description", exact: true })
    .fill("This explains the **new behavior**.");
  await page
    .getByRole("button", { name: "Create pull request", exact: true })
    .click();
  await react(page.locator(".pull-conversation > article.discussion-card"));
  await page.getByRole("link", { name: "Files changed", exact: true }).click();
  await expect(page.getByText("1 changed file", { exact: true })).toBeVisible();
  const changedFiles = page.locator(
    'file-tree-container[aria-label="Changed files"]',
  );
  await expect(
    changedFiles.getByRole("treeitem", { name: "README.md", exact: true }),
  ).toHaveAttribute("aria-selected", "true");
  await expect(page.getByText("Review files", { exact: true })).toBeVisible();
  await expect(page.locator(".change-tree-header")).toContainText("1 file");
  await expect(page.locator(".diff-panel")).toContainText("New content");
  const inlineThread = page.locator(".diff-panel #review-thread-1");
  await expect(inlineThread).toBeVisible();
  await expect(page.locator(".inline-review-list")).toHaveCount(0);
  await page
    .getByRole("button", { name: "Previous unresolved", exact: true })
    .click();
  await expect(inlineThread).toBeFocused();
  await expect(
    inlineThread.getByRole("button", { name: "Apply suggestion" }),
  ).toBeVisible();
  await selectTheme(page, "light");
  await expectNoAccessibilityViolations(page);
  await selectDarkTheme(page);
  await react(inlineThread);
  await inlineThread.getByRole("button", { name: "Apply suggestion" }).click();
  await page
    .getByRole("dialog", { name: "Commit suggestion", exact: true })
    .getByRole("button", { name: "Commit changes" })
    .click();
  await page
    .getByRole("navigation", { name: "Pull request" })
    .getByRole("link", { name: "Conversation", exact: true })
    .click();
  const outdatedThread = page.locator(
    ".pull-conversation-threads #review-thread-1",
  );
  await expect(outdatedThread).toContainText("Consider a clearer opening.");
  await expect(outdatedThread).toContainText("Outdated");
  await outdatedThread
    .getByRole("button", { name: "Resolve", exact: true })
    .click();
  await expect(outdatedThread).toContainText("Resolved");
  await expect(
    outdatedThread.locator(".review-thread-details"),
  ).toHaveAttribute("data-state", "closed");
  await outdatedThread.locator(".review-thread-summary").click();
  await outdatedThread
    .getByRole("textbox", { name: "Reply", exact: true })
    .fill("I will update the wording.");
  await outdatedThread
    .getByRole("button", { name: "Reply", exact: true })
    .click();
  await expect(outdatedThread).toContainText("I will update the wording.");
  await react(outdatedThread.locator(".review-reply"));
  await expectNoAccessibilityViolations(page);

  await page
    .getByRole("navigation", { name: "Pull request" })
    .getByRole("link", { name: "Files changed", exact: true })
    .click();
  await page
    .getByRole("button", { name: "Review changes", exact: true })
    .click();
  await page
    .getByRole("textbox", { name: "Review summary", exact: true })
    .fill("Ready to merge.");
  await page.getByLabel("Approve").check();
  await page.getByRole("button", { name: "Submit review" }).click();
  await expect(page.locator(".review-event")).toContainText(
    "Bob approved these changes",
  );
  await expect(page.locator(".required-checks")).toContainText(
    "All required checks have passed",
  );
  await expect(
    page.getByRole("button", { name: "Merge pull request", exact: true }),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Select merge method", exact: true }),
  ).toBeVisible();
  await page
    .getByRole("textbox", { name: "Comment", exact: true })
    .fill("Verified in the browser.");
  await page.getByRole("button", { name: "Comment", exact: true }).click();
  await expect(page.locator(".discussion-thread")).toContainText(
    "Verified in the browser.",
  );
  await react(page.locator(".review-event"));
  await react(page.locator(".discussion-thread article.discussion-card"));
  expect(reactionWrites).toEqual([
    "pulls/2",
    "pulls/2/threads/1",
    "pulls/2/threads/1/replies/1",
    "pulls/2/reviews/1",
    "pulls/2/comments/1",
  ]);
  await page
    .getByRole("button", { name: "Close pull request", exact: true })
    .click();
  await expect(page.locator(".pull-state")).toHaveText("Closed");

  lifecycle.branchesAvailable = false;
  await page.reload();
  await expect(
    page.getByText(/original commit IDs remain recorded/),
  ).toBeVisible();
  await expect(page.locator(".pull-conversation")).toContainText(
    "Verified in the browser.",
  );
  await expect(page.locator(".review-event")).toContainText("Head unavailable");

  lifecycle.branchesAvailable = true;
  lifecycle.state = "open";
  await page.reload();
  await page
    .getByRole("button", { name: "Merge pull request", exact: true })
    .click();
  await expect(
    page.getByRole("textbox", { name: "Merge commit message" }),
  ).toBeVisible();
  await expect(page.getByRole("alert")).toHaveCount(0);
  await page.getByRole("button", { name: "Cancel", exact: true }).click();
  await expect(
    page.getByRole("button", { name: "Confirm merge", exact: true }),
  ).toHaveCount(0);
  await page
    .getByRole("button", { name: "Merge pull request", exact: true })
    .click();
  await page
    .getByRole("button", { name: "Confirm merge", exact: true })
    .click();
  await expect(page.getByRole("alert")).toContainText(
    "The merge may have completed",
  );
  lifecycle.branchesAvailable = false;
  await page.reload();
  await expect(
    page.getByRole("button", { name: "Retry merge", exact: true }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Retry merge", exact: true }).click();
  await expect(page.locator(".pull-state")).toHaveText("Merged");
  await expect(page.locator(".pull-merge-note")).toContainText(
    "Local operator created merge commit",
  );

  await page.setViewportSize({ width: 360, height: 800 });
  await expectNoAccessibilityViolations(page);
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth),
  ).toBeLessThanOrEqual(360);
});

test("a paginated viewed-files read cannot expire a newer sign-in", async ({
  page,
}) => {
  const fixture = await mockPullRequest(page);
  const path = "1".repeat(64),
    revision = "2".repeat(64);
  let signIn = "01900000-0000-7000-8000-000000000090";
  let sessions = 0,
    continuations = 0;
  let finish = () => {};
  let completed = false;
  await page.route("**/api/session", (route) => {
    sessions += 1;
    return route.fulfill({
      json: {
        authenticated: true,
        mode: "oidc",
        csrf: "csrf",
        sign_in_id: signIn,
        can_sign_up: false,
        user: { issuer: "fixture", subject: "alice", name: "Alice" },
      },
    });
  });
  await page.route("**/api/repos/team/project/changes?**", (route) =>
    route.fulfill({
      json: {
        base: fixture.mergeBase,
        base_tip: fixture.pull().base_oid,
        commit: fixture.pull().head_oid,
        changes: [
          {
            path: "README.md",
            path_hex: "524541444d452e6d64",
            kind: "Modified",
            old: null,
            new: null,
            view_id: path + revision,
          },
        ],
      },
    }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/pulls/1/viewed",
    async (route) => {
      const query = new URL(route.request().url()).searchParams;
      if (!query.has("after"))
        return route.fulfill({ json: { version: 1, files: {}, next: "page" } });
      expect(query.get("version")).toBe("1");
      continuations += 1;
      if (continuations === 1) {
        await new Promise<void>((resolve) => {
          finish = resolve;
        });
        await route.fulfill({
          status: 401,
          json: { error: { message: "Old sign-in" } },
        });
        completed = true;
        return;
      }
      return route.fulfill({
        json: { version: 1, files: { [path]: revision }, next: null },
      });
    },
  );
  await page.goto("/team/project/pull/1/files");
  await expect.poll(() => continuations).toBe(1);
  signIn = "01900000-0000-7000-8000-000000000091";
  await page.evaluate(() =>
    window.dispatchEvent(new Event("crab-session-expired")),
  );
  const viewed = page.getByRole("checkbox", {
    name: "Viewed README.md",
    exact: true,
  });
  await expect(viewed).toBeChecked();
  expect(continuations).toBe(2);
  const currentSessions = sessions;
  finish();
  await expect.poll(() => completed).toBe(true);
  await page.evaluate(
    () =>
      new Promise<void>((resolve) => requestAnimationFrame(() => resolve())),
  );
  expect(sessions).toBe(currentSessions);
  await expect(viewed).toBeChecked();
});

test("authors can inspect the proposed changes and return to an editable draft", async ({
  page,
}) => {
  await mockPullRequest(page);
  await page.goto("/team/project/compare");
  const title = page.getByRole("textbox", { name: "Title", exact: true });
  await expect(page.getByText("1 file changed", { exact: true })).toBeVisible();
  await expect(page.locator(".compare-picker code")).toHaveText([
    "aaaaaaa",
    "bbbbbbb",
  ]);
  await expect(title).toHaveValue("");
  await page.getByRole("button", { name: "Use title “Docs”" }).click();
  await expect(title).toBeFocused();
  await expect(title).toHaveValue("Docs");
  await title.fill("Document the repository");
  await page.getByRole("button", { name: "Review diff" }).click();
  await expect(
    page.getByRole("group", { name: "Proposed changes" }),
  ).toBeFocused();
  await page.getByRole("button", { name: "Back to form" }).click();
  await expect(
    page.getByRole("heading", { name: "Open a pull request" }),
  ).toBeFocused();
  await expect(title).toHaveValue("Document the repository");
  await expect(page.getByRole("button", { name: /Use title/ })).toHaveCount(0);
});

test("swapping branches compares the reversed tips without replacing the proposal", async ({
  page,
}) => {
  const { pull } = await mockPullRequest(page);
  const { base_oid, head_oid } = pull();
  await page.route(
    (url) =>
      url.pathname.endsWith("/changes") &&
      url.searchParams.get("rev") === "refs/heads/main",
    (route) => {
      expect(new URL(route.request().url()).searchParams.get("base")).toBe(
        "refs/heads/feature/docs",
      );
      return route.fulfill({
        json: {
          base: base_oid,
          base_tip: head_oid,
          commit: base_oid,
          changes: [],
        },
      });
    },
  );
  await page.goto("/team/project/compare?title=Proposed");
  const swap = page.getByRole("button", {
    name: "Swap base and compare branches",
  });
  const create = page.getByRole("button", {
    name: "Create pull request",
    exact: true,
  });
  await expect(create).toBeEnabled();
  await swap.click();
  await expect(
    page.getByText("The head branch has no commits to propose."),
  ).toBeVisible();
  await expect(page.locator(".compare-picker code")).toHaveText([
    "bbbbbbb",
    "aaaaaaa",
  ]);
  await expect(create).toBeDisabled();
  await swap.click();
  await expect(create).toBeEnabled();
  await expect(
    page.getByRole("textbox", { name: "Title", exact: true }),
  ).toHaveValue("Proposed");
});
