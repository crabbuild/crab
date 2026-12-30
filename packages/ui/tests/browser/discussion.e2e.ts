import type { Comment } from "@/components/discussion/conversation/model";
import { chooseSelectOption } from "./select";
import { conversationPage } from "./conversation";
import { emptyReactions, fulfillIdleReads } from "./fixtures";
import { expect, test, type Page } from "@playwright/test";
import {
  expectNoAccessibilityViolations,
  selectDarkTheme,
  selectTheme,
} from "./accessibility";

async function openDiscussion(page: Page) {
  const record = {
    reactions: emptyReactions(),
    number: 1,
    author: { name: "Alice", profile: null },
    body: "Original description",
    version: 1,
    created_at: 1_700_000_000_000,
    updated_at: 1_700_000_000_000,
    can_edit: true,
    can_close: true,
  };
  let issue = { ...record, title: "Keyboard discussion", state: "open" };
  const comments: Comment[] = [{ ...record, body: "Original comment" }];
  const repositoryId = "00000000-0000-4000-8000-000000000099";
  let preference = { mode: "inherit", version: 0 };
  await page.route("**/api/**", async (route) => {
    if (await fulfillIdleReads(route)) return;
    const request = route.request();
    const path = new URL(request.url()).pathname;
    if (path.endsWith("/issues/pins") && request.method() === "GET")
      return route.fulfill({
        json: { version: 0, items: [], can_manage: true },
      });
    if (path.endsWith("/conversation"))
      return conversationPage(route, { comments });
    if (
      path === "/api/repos/team/project/issues/1/projects" &&
      request.method() === "GET"
    )
      return route.fulfill({ json: { items: [], can_manage: true } });
    if (
      path === "/api/repos/team/project/issues/1/hierarchy" &&
      request.method() === "GET"
    )
      return route.fulfill({
        json: {
          hierarchy: {
            parent: null,
            version: 0,
            progress: { total: 0, closed: 0 },
            children: [],
            next: null,
          },
          can_manage: true,
        },
      });
    if (path.endsWith("/links"))
      return route.fulfill({
        json: { items: [], next: null, can_manage: false },
      });
    if (path.endsWith("/activity"))
      return route.fulfill({ json: { items: [], next: null } });
    if (/\/(issues|pulls)\/\d+\/milestone$/.test(path))
      return route.fulfill({
        json: { milestone: null, version: 0, can_manage: true },
      });
    let json: unknown;
    if (path === "/api/session") {
      json = {
        authenticated: true,
        mode: "oidc",
        csrf: "test-csrf",
        user: { issuer: "test", subject: "alice", name: "Alice" },
      };
    } else if (path === "/api/notifications/unread") {
      expect(request.method()).toBe("GET");
      json = { unread: false };
    } else if (path === "/api/repos/team/project/issues/1/subscription") {
      if (request.method() === "PUT") {
        expect(request.headers()["x-csrf-token"]).toBe("test-csrf");
        expect(request.headers()["x-crab-repository-id"]).toBe(repositoryId);
        const input = request.postDataJSON();
        expect(input).toEqual({ mode: "follow", version: preference.version });
        preference = { mode: input.mode, version: preference.version + 1 };
      } else {
        expect(request.method()).toBe("GET");
      }
      json = preference;
    } else if (path === "/api/repos") {
      json = {
        repositories: [
          {
            id: repositoryId,
            owner: "team",
            name: "project",
            description: "",
            access: "write",
            archive_version: 0,
            archived: false,
            protection_version: 0,
            protected_branches: [],
          },
        ],
      };
    } else if (path === "/api/repos/team/project/issues/1/state") {
      const input = request.postDataJSON();
      if (input.version !== issue.version)
        return route.fulfill({
          status: 409,
          headers: { "X-Crab-Write-Outcome": "rejected" },
          json: { error: { code: "conflict", message: "Content changed" } },
        });
      issue = { ...issue, state: input.state, version: issue.version + 1 };
      const saved = input.body
        ? { ...record, number: comments.length + 1, body: input.body }
        : null;
      if (saved) comments.push(saved);
      json = { comment: saved };
    } else if (path === "/api/repos/team/project/issues/1") {
      if (request.method() === "PATCH") {
        const update = request.postDataJSON() as {
          version: number;
          title?: string;
          body?: string;
          state?: string;
        };
        if (update.version !== issue.version) {
          await route.fulfill({
            status: 409,
            json: { error: { code: "conflict", message: "Content changed" } },
          });
          return;
        }
        issue = { ...issue, ...update, version: issue.version + 1 };
      }
      json = issue;
    } else if (path === "/api/repos/team/project/issues/1/comments") {
      if (request.method() === "POST") {
        const input = request.postDataJSON() as { body: string };
        const comment = {
          ...record,
          number: comments.length + 1,
          body: input.body,
        };
        comments.push(comment);
        json = comment;
      } else json = { items: comments, next: null };
    } else if (path === "/api/repos/team/project/issues/1/comments/1") {
      if (request.method() === "PATCH") {
        const input = request.postDataJSON() as {
          body: string;
          version: number;
        };
        if (input.version !== comments[0].version) {
          await route.fulfill({
            status: 409,
            json: { error: { code: "conflict", message: "Content changed" } },
          });
          return;
        }
        comments[0] = {
          ...comments[0],
          body: input.body,
          version: comments[0].version + 1,
        };
      }
      json = comments[0];
    } else
      throw new Error(
        `Unexpected discussion request: ${request.method()} ${path}`,
      );
    await route.fulfill({ json });
  });
  await page.goto("/team/project/issues/1");
  await expect(
    page.getByRole("heading", { name: "Keyboard discussion #1" }),
  ).toBeVisible();
  await expect(
    page.getByRole("complementary", { name: "Issue navigation" }),
  ).toHaveCount(0);
  await expect(
    page.getByRole("button", { name: "Comment #1 actions", exact: true }),
  ).toBeVisible();
  return {
    comments,
    changeIssue: (body: string) => {
      issue = {
        ...issue,
        title: "Updated elsewhere",
        body,
        version: issue.version + 1,
      };
    },
    changeComment: (body: string) => {
      comments[0] = { ...comments[0], body, version: comments[0].version + 1 };
    },
  };
}

test("issue notification settings save a discussion override", async ({
  page,
}) => {
  await openDiscussion(page);
  const trigger = page.getByRole("button", { name: "Notification settings" });
  await trigger.click();
  const dialog = page.getByRole("dialog", { name: "Issue notifications" });
  const choice = dialog.getByLabel("Notify me about");
  await expect(choice).toHaveText("Use repository setting");
  await chooseSelectOption(choice, "follow");
  await dialog.getByRole("button", { name: "Save preference" }).click();
  await expect(dialog).toBeHidden();
  await trigger.click();
  await expect(choice).toHaveText("All discussion activity");
});

test("adding an issue to a project uses a new item revision independently of project settings", async ({
  page,
}) => {
  await openDiscussion(page);
  const project = {
    id: "00000000-0000-4000-8000-000000000010",
    definition: {
      name: "Delivery",
      description: "",
      readme: "",
      statuses: ["Todo"],
      fields: [],
      views: [
        {
          id: "00000000-0000-4000-8000-000000000011",
          name: "Table",
          layout: "table",
          query: "",
          status: null,
          hide_closed: false,
        },
      ],
      is_template: false,
    },
    version: 7,
    archived: false,
    created_at: 1,
    updated_at: 1,
  };
  const root = "/api/repos/team/project/projects";
  await page.route(
    (url) => url.pathname === root,
    (route) =>
      route.fulfill({
        json: { items: [project], next: null, can_manage: true },
      }),
  );
  await page.route(
    (url) => url.pathname === `${root}/commands`,
    (route) => {
      const { command } = route.request().postDataJSON();
      return route.fulfill({
        json:
          command.version === 0
            ? { outcome: "applied", project: project.id, version: 8 }
            : {
                outcome: "item_conflict",
                project: project.id,
                item: command.item.id,
                version: 0,
              },
      });
    },
  );
  await page
    .getByRole("button", { name: "Add to a project", exact: true })
    .click();
  const dialog = page.getByRole("dialog", {
    name: "Add to a project",
    exact: true,
  });
  await dialog.getByLabel("Project", { exact: true }).click();
  await page.getByRole("option", { name: "Delivery", exact: true }).click();
  await dialog
    .getByRole("button", { name: "Add to project", exact: true })
    .click();
  await expect(dialog).toHaveCount(0);
});

test("issue editing and state changes retain a keyboard continuation point", async ({
  page,
}) => {
  await openDiscussion(page);
  await expectNoAccessibilityViolations(page);
  await selectDarkTheme(page);
  const edit = page.getByRole("button", { name: "Edit issue", exact: true });
  await edit.focus();
  await page.keyboard.press("Enter");
  await expect(page.getByLabel("Title", { exact: true })).toBeFocused();
  await expectNoAccessibilityViolations(page);
  await page.getByRole("button", { name: "Cancel edit", exact: true }).click();
  await expect(edit).toBeFocused();
  await page.keyboard.press("Enter");
  await page.getByLabel("Title", { exact: true }).fill("Updated discussion");
  await page.getByRole("button", { name: "Save changes", exact: true }).click();
  await expect(edit).toBeFocused();
  await expect(
    page.getByRole("heading", { name: "Updated discussion #1" }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Close issue", exact: true }).click();
  await expect(
    page.getByRole("button", { name: "Reopen issue", exact: true }),
  ).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(
    page.getByRole("button", { name: "Close issue", exact: true }),
  ).toBeFocused();
});

test("comment edits restore focus and Markdown preview posts reset to Write", async ({
  page,
}) => {
  await openDiscussion(page);
  const card = page.locator("#issuecomment-1");
  const edit = card.getByRole("button", {
    name: "Comment #1 actions",
    exact: true,
  });
  await edit.click();
  await page
    .getByRole("menuitem", { name: "Edit comment", exact: true })
    .click();
  const editComment = page.getByRole("textbox", {
    name: "Edit comment",
    exact: true,
  });
  await expect(editComment).toBeFocused();
  const focusBorder = await editComment.evaluate((textarea) => {
    const style = getComputedStyle(textarea);
    return {
      boxShadow: style.boxShadow,
      outlineStyle: style.outlineStyle,
    };
  });
  expect(focusBorder.outlineStyle).toBe("none");
  expect(focusBorder.boxShadow).toContain("0px 0px 0px 2px");
  await card.getByRole("button", { name: "Cancel edit", exact: true }).click();
  await expect(edit).toBeFocused();
  await edit.click();
  await page
    .getByRole("menuitem", { name: "Edit comment", exact: true })
    .click();
  await page
    .getByRole("textbox", { name: "Edit comment", exact: true })
    .fill("Edited comment");
  await card.getByRole("button", { name: "Save comment", exact: true }).click();
  await expect(edit).toBeFocused();
  await expect(card.getByText("Edited comment", { exact: true })).toBeVisible();

  const editor = page.locator(".new-comment");
  await editor
    .getByRole("textbox", { name: "Comment", exact: true })
    .fill("**New comment**");
  await editor.getByRole("tab", { name: "Write", exact: true }).focus();
  await page.keyboard.press("ArrowRight");
  await expect(
    editor.getByRole("tab", { name: "Preview", exact: true }),
  ).toBeFocused();
  await expect(
    editor.getByRole("tabpanel", { name: "Preview", exact: true }),
  ).toContainText("New comment");
  const controlledPanels = await editor
    .getByRole("tab")
    .evaluateAll((tabs) =>
      tabs.every(
        (tab) =>
          document
            .getElementById(tab.getAttribute("aria-controls") ?? "")
            ?.getAttribute("role") === "tabpanel",
      ),
    );
  expect(controlledPanels).toBe(true);
  await page.keyboard.press("Tab");
  await expect(
    editor.getByRole("tabpanel", { name: "Preview", exact: true }),
  ).toBeFocused();
  await editor.getByRole("button", { name: "Comment", exact: true }).click();
  await expect(editor.getByRole("status")).toHaveText("Comment posted.");
  await expect(
    editor.getByRole("textbox", { name: "Comment", exact: true }),
  ).toBeFocused();
  await expect(
    editor.getByRole("textbox", { name: "Comment", exact: true }),
  ).toHaveValue("");
  await expect(page.locator("#issuecomment-2")).toContainText("New comment");
});

test("failed posts preserve drafts and slow replies do not steal focus", async ({
  page,
}) => {
  await openDiscussion(page);
  const editor = page.locator(".new-comment");
  const textbox = editor.getByRole("textbox", { name: "Comment", exact: true });
  await textbox.fill("Keep my draft");
  const url = /\/issues\/1\/comments(?:\?.*)?$/;
  await page.route(url, (route) =>
    route.fulfill({
      status: 502,
      json: { error: { message: "Storage unavailable" } },
    }),
  );
  await editor.getByRole("button", { name: "Comment", exact: true }).click();
  await expect(editor.getByRole("alert")).toContainText(
    "Your draft is still in this form.",
  );
  await expect(textbox).toBeFocused();
  await expect(textbox).toHaveValue("Keep my draft");
  await page.unroute(url);

  let release!: () => void;
  const gate = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route(url, async (route) => {
    await gate;
    await route.fallback();
  });
  try {
    await editor.getByRole("button", { name: "Comment", exact: true }).click();
    await expect(
      editor.getByRole("button", { name: "Posting…", exact: true }),
    ).toBeDisabled();
    const elsewhere = page.getByRole("button", {
      name: "Refresh conversation",
      exact: true,
    });
    await elsewhere.focus();
    release();
    await expect(editor.getByRole("status")).toHaveText("Comment posted.");
    await expect(elsewhere).toBeFocused();
  } finally {
    release();
  }
});

test("header controls remain reachable on narrow screens in both themes", async ({
  page,
}) => {
  await openDiscussion(page);
  const header = page.locator(".global-header");
  const userMenu = header.getByRole("button", {
    name: "Open user menu",
    exact: true,
  });
  for (const theme of ["light", "dark"] as const) {
    await selectTheme(page, theme);
    for (const width of [320, 390, 640, 900, 1280]) {
      await page.setViewportSize({ width, height: 900 });
      const obscured = await header
        .locator("a:visible, summary:visible, button:visible, select:visible")
        .evaluateAll((controls) =>
          controls
            .filter((control) => {
              const rect = control.getBoundingClientRect();
              const hit = document.elementFromPoint(
                rect.x + rect.width / 2,
                rect.y + rect.height / 2,
              );
              return (
                rect.left < 0 ||
                rect.right > innerWidth ||
                !hit ||
                !control.contains(hit)
              );
            })
            .map((control) => control.textContent?.trim()),
        );
      expect(obscured, `${theme} at ${width}px`).toEqual([]);
      await userMenu.click();
      const menu = page.getByRole("menu");
      await expect(menu).toBeVisible();
      const bounds = await menu.boundingBox();
      expect(bounds).not.toBeNull();
      expect(bounds!.x).toBeGreaterThanOrEqual(0);
      expect(bounds!.x + bounds!.width).toBeLessThanOrEqual(width);
      await page.keyboard.press("Escape");
      await expect(menu).toHaveCount(0);
    }
  }
});

for (const kind of ["issue", "comment"] as const) {
  test(`${kind} conflicts require explicit review and retain drafts through repeated races`, async ({
    page,
  }) => {
    const fixture = await openDiscussion(page);
    const change =
      kind === "issue" ? fixture.changeIssue : fixture.changeComment;
    const edit = page.getByRole("button", {
      name: kind === "issue" ? "Edit issue" : "Comment #1 actions",
      exact: true,
    });
    await edit.click();
    if (kind === "comment")
      await page
        .getByRole("menuitem", { name: "Edit comment", exact: true })
        .click();
    const form =
      kind === "issue"
        ? page.locator(".discussion-compose.panel")
        : page.locator(".comment-edit");
    const draft = form.getByRole("textbox", {
      name: kind === "issue" ? "Description" : "Edit comment",
      exact: true,
    });
    const save = form.getByRole("button", {
      name: kind === "issue" ? "Save changes" : "Save comment",
      exact: true,
    });
    let writes = 0;
    page.on("request", (request) => {
      if (request.method() === "PATCH") writes++;
    });
    await draft.fill("My unsaved changes");
    if (kind === "issue")
      await form.getByLabel("Title", { exact: true }).fill("My title");
    change("Saved **elsewhere** <script>untrusted</script>");
    await save.click();
    const review = form.getByRole("region", { name: "Review newer content" });
    await expect(review).toContainText(
      "Saved **elsewhere** <script>untrusted</script>",
    );
    await expect(review).toBeFocused();
    await expect(save).toBeDisabled();
    await expect(draft).toHaveValue("My unsaved changes");
    await review
      .getByRole("button", { name: "Continue with my draft" })
      .click();
    await expect(save).toBeFocused();
    await expect(draft).toHaveValue("My unsaved changes");
    expect(writes).toBe(1);
    change("Another concurrent edit");
    await save.click();
    await expect(review).toContainText("version 3");
    await expect(review).toContainText("Another concurrent edit");
    await review.getByRole("button", { name: "Use saved content" }).click();
    await expect(draft).toHaveValue("Another concurrent edit");
    if (kind === "issue")
      await expect(form.getByLabel("Title", { exact: true })).toHaveValue(
        "Updated elsewhere",
      );
    expect(writes).toBe(2);
    await draft.fill("Another concurrent edit\n\nMy additions");
    await save.click();
    await expect(edit).toBeFocused();
    const rendered =
      kind === "issue"
        ? page.locator(".issue-detail .discussion-main > .discussion-card")
        : page.locator("#issuecomment-1");
    await expect(rendered).toContainText("My additions");
    await page.reload();
    await expect(rendered).toContainText("Another concurrent edit");
    await expect(rendered).toContainText("My additions");
    expect(writes).toBe(3);
  });
}

test("a failed conflict read retains the draft and can be retried without publishing", async ({
  page,
}) => {
  const fixture = await openDiscussion(page);
  await page.getByRole("button", { name: "Edit issue", exact: true }).click();
  const draft = page.getByRole("textbox", { name: "Description", exact: true });
  await draft.fill("Keep this draft through read failures");
  fixture.changeIssue("Saved while editing");
  const url = /\/issues\/1\?/;
  await page.route(url, (route) =>
    route.request().method() === "GET"
      ? route.fulfill({
          status: 502,
          json: { error: { message: "Storage unavailable" } },
        })
      : route.fallback(),
  );
  const save = page.getByRole("button", { name: "Save changes", exact: true });
  await save.click();
  const review = page.getByRole("region", { name: "Review newer content" });
  await expect(
    review.getByRole("alert").filter({ hasText: "Unable to load" }),
  ).toBeVisible();
  await expect(save).toBeDisabled();
  await expect(draft).toHaveValue("Keep this draft through read failures");
  await page.unroute(url);
  await review.getByRole("button", { name: "Try again", exact: true }).click();
  await expect(review).toContainText("Saved while editing");
  await review.getByRole("button", { name: "Continue with my draft" }).click();
  await expect(draft).toHaveValue("Keep this draft through read failures");
  await expect(save).toBeEnabled();
});

test("comment header menus copy canonical content and stay reachable on desktop and mobile", async ({
  page,
  context,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  const f = await openDiscussion(page);
  f.comments[0].body = "**Original comment**\n\nA second paragraph.";
  await page.reload();
  const card = page.locator("#issuecomment-1");
  const trigger = card.getByRole("button", {
    name: "Comment #1 actions",
    exact: true,
  });
  for (const width of [1740, 375])
    for (const theme of ["light", "dark"] as const) {
      await page.setViewportSize({ width, height: 1000 });
      await selectTheme(page, theme);
      await expect(
        card.getByRole("button", { name: "Edit comment", exact: true }),
      ).toHaveCount(0);
      expect(await trigger.evaluate((node) => !!node.closest("header"))).toBe(
        true,
      );
      await trigger.focus();
      await page.keyboard.press("Enter");
      const menu = page.getByRole("menu");
      await expect(
        page.getByRole("menuitem", { name: "Copy link", exact: true }),
      ).toBeFocused();
      const bounds = (await menu.boundingBox())!;
      expect(bounds.x).toBeGreaterThanOrEqual(0);
      expect(bounds.x + bounds.width).toBeLessThanOrEqual(width);
      await expectNoAccessibilityViolations(page);
      await page.keyboard.press("Escape");
      await expect(trigger).toBeFocused();
      await trigger.click();
      await page
        .getByRole("menuitem", { name: "Copy link", exact: true })
        .click();
      await expect(menu).toHaveCount(0);
      expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(
        new URL("/team/project/issues/1#issuecomment-1", page.url()).href,
      );
      await trigger.click();
      await page
        .getByRole("menuitem", { name: "Copy Markdown", exact: true })
        .click();
      await expect(menu).toHaveCount(0);
      expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(
        f.comments[0].body,
      );
      expect(
        await page.evaluate(() => document.documentElement.scrollWidth),
      ).toBe(width);
    }
});

test("clipboard failure stays actionable without claiming a successful copy", async ({
  page,
}) => {
  await openDiscussion(page);
  await page.evaluate(() => {
    navigator.clipboard.writeText = () =>
      Promise.reject(new DOMException("Denied", "NotAllowedError"));
  });
  const card = page.locator("#issuecomment-1");
  await card.getByRole("button", { name: "Comment #1 actions" }).click();
  await page
    .getByRole("menuitem", { name: "Copy Markdown", exact: true })
    .click();
  await expect(page.getByRole("menu").getByRole("alert")).toContainText(
    "Unable to copy",
  );
  await expect(card.getByRole("status")).toHaveText("");
  await page
    .getByRole("menuitem", { name: "Edit comment", exact: true })
    .click();
  await expect(
    card.getByRole("textbox", { name: "Edit comment", exact: true }),
  ).toBeFocused();
});

test("moderator menus hide, reveal and restore comments with native versions and focus", async ({
  page,
}) => {
  const f = await openDiscussion(page);
  let state: { version: number; reason: string | null } = {
    version: 0,
    reason: null,
  };
  await page.route(
    (url) => url.pathname.endsWith("/issues/1/lock"),
    (route) =>
      route.fulfill({
        json: {
          version: 1,
          locked: false,
          reason: null,
          can_manage: true,
          can_post: true,
        },
      }),
  );
  await page.route(
    (url) => url.pathname.endsWith("/comment-visibility/issues/1/comments/1"),
    async (route) => {
      const body = route.request().postDataJSON();
      expect(route.request().headers()["x-crab-repository-id"]).toBe(
        "00000000-0000-4000-8000-000000000099",
      );
      expect(route.request().headers()["x-csrf-token"]).toBe("test-csrf");
      expect(body.version).toBe(state.version);
      state = {
        version: state.version + 1,
        reason: body.change.kind === "hide" ? body.change.reason : null,
      };
      f.comments[0].minimization = {
        version: state.version,
        reason: state.reason as "off_topic" | null,
      };
      await route.fulfill({ json: state });
    },
  );
  await page.reload();
  const card = page.locator("#issuecomment-1");
  const trigger = card.getByRole("button", { name: "Comment #1 actions" });
  await trigger.click();
  await page
    .getByRole("menuitem", { name: "Hide comment", exact: true })
    .click();
  const dialog = page.getByRole("dialog", {
    name: "Hide comment",
    exact: true,
  });
  await chooseSelectOption(
    dialog.getByRole("combobox", { name: "Reason" }),
    "off_topic",
  );
  await dialog
    .getByRole("button", { name: "Hide comment", exact: true })
    .click();
  await expect(dialog).toHaveCount(0);
  await expect(card.getByText("Original comment", { exact: true })).toHaveCount(
    0,
  );
  const show = card.getByRole("button", { name: "Show comment", exact: true });
  await expect(show).toBeFocused();
  await trigger.click();
  await expect(
    page.getByRole("menuitem", { name: "Copy Markdown", exact: true }),
  ).toHaveCount(0);
  await expect(
    page.getByRole("menuitem", { name: "Edit comment", exact: true }),
  ).toHaveCount(0);
  await page.keyboard.press("Escape");
  await show.click();
  await expect(
    card.getByText("Original comment", { exact: true }),
  ).toBeVisible();
  await card
    .getByRole("button", { name: "Collapse comment", exact: true })
    .click();
  await trigger.click();
  await page
    .getByRole("menuitem", { name: "Unhide comment", exact: true })
    .click();
  await expect(trigger).toBeFocused();
  await expect(
    card.getByText("Original comment", { exact: true }),
  ).toBeVisible();
  expect(state).toEqual({ version: 2, reason: null });
  await page.reload();
  await expect(
    card.getByText("Original comment", { exact: true }),
  ).toBeVisible();
  await expectNoAccessibilityViolations(page);
});

test("readers retain copy actions without edit or moderation controls", async ({
  page,
}) => {
  const f = await openDiscussion(page);
  f.comments[0].can_edit = false;
  await page.reload();
  const card = page.locator("#issuecomment-1");
  await card.getByRole("button", { name: "Comment #1 actions" }).click();
  await expect(page.getByRole("menu").getByRole("menuitem")).toHaveText([
    "Copy link",
    "Copy Markdown",
    "Create sub-issue",
  ]);
});

test("long author names wrap without displacing the comment menu", async ({
  page,
}) => {
  const f = await openDiscussion(page);
  f.comments[0].author = { name: "LongAuthor".repeat(15), profile: null };
  await page.setViewportSize({ width: 375, height: 844 });
  await page.reload();
  const trigger = page
    .locator("#issuecomment-1 header")
    .getByRole("button", { name: "Comment #1 actions" });
  await expect(trigger).toBeVisible();
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(
    375,
  );
  await trigger.click();
  await expect(
    page.getByRole("menuitem", { name: "Copy link", exact: true }),
  ).toBeVisible();
});

test("checking an issue task preserves the source and rejects concurrent changes", async ({
  page,
}) => {
  const f = await openDiscussion(page);
  const source = "- [x] First\n  - [ ] Next\n\n```\n- [ ] Example\n```";
  f.changeIssue(source);
  await page.reload();
  const task = page.getByRole("checkbox", { name: "Next", exact: true });
  const saved = page.waitForRequest(
    (request) =>
      request.method() === "PATCH" &&
      new URL(request.url()).pathname.endsWith("/issues/1"),
  );
  await task.click();
  expect((await saved).postDataJSON()).toEqual({
    version: 2,
    body: source.replace("[ ] Next", "[x] Next"),
  });
  await expect(task).toBeChecked();
  await expect(page.getByText("2 of 2 tasks complete")).toBeVisible();
  await page.reload();
  await expect(task).toBeChecked();
  f.changeIssue("Another edit");
  await task.click();
  await expect(
    page.getByText("Refresh this issue before updating tasks."),
  ).toBeVisible();
  await expect(task).toBeChecked();
  await page.getByRole("button", { name: "Refresh", exact: true }).click();
  await expect(page.getByText("Another edit")).toBeVisible();
});

test("a comment can start an editable child issue without changing the comment", async ({
  page,
}) => {
  const f = await openDiscussion(page);
  await expect(
    page.getByRole("button", { name: "Add sub-issue", exact: true }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Comment #1 actions" }).click();
  await page.getByRole("menuitem", { name: "Create sub-issue" }).click();
  const dialog = page.getByRole("dialog", { name: "Add a sub-issue" });
  await expect(dialog.getByLabel("Title", { exact: true })).toHaveValue(
    "Original comment",
  );
  await expect(dialog.getByLabel("Description", { exact: true })).toHaveValue(
    "[Original comment](/team/project/issues/1#issuecomment-1)\n\n> Original comment",
  );
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  expect(f.comments[0].body).toBe("Original comment");
});

test("issue sidebar includes populated project fields with status", async ({
  page,
}) => {
  await openDiscussion(page);
  await page.route(
    (url) => url.pathname.endsWith("/issues/1/projects"),
    (route) =>
      route.fulfill({
        json: {
          can_manage: false,
          items: [
            {
              project: {
                id: "planning",
                definition: {
                  name: "Launch",
                  fields: [
                    { id: "size", name: "Estimate" },
                    { id: "unset", name: "Empty field" },
                  ],
                },
              },
              item: {
                status: "In progress",
                priority: 2,
                values: { size: "8 points" },
                end: "2026-06-15",
              },
            },
          ],
        },
      }),
  );
  await page.reload();
  const sidebar = page.locator(".discussion-projects");
  await expect(sidebar.getByText("Estimate")).toBeVisible();
  await expect(sidebar.getByText("8 points")).toBeVisible();
  await expect(sidebar.getByText("High")).toBeVisible();
  await expect(sidebar.getByText("Empty field")).toHaveCount(0);
});
