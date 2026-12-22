import { mockDiscussionCreation } from "./discussion-creation-fixture";
import { expect, test, type Page } from "@playwright/test";
import { emptyIssueTemplates } from "./fixtures";
import {
  expectNoAccessibilityViolations,
  selectDarkTheme,
} from "./accessibility";

async function chooseMetadata(page: Page) {
  await page
    .getByRole("button", { name: "Choose labels", exact: true })
    .click();
  await page.getByRole("checkbox", { name: "bug", exact: true }).check();
  await page.getByRole("button", { name: "Done", exact: true }).click();
  await page
    .getByRole("button", { name: "Choose assignees", exact: true })
    .click();
  await page
    .getByRole("checkbox", { name: "Local operator", exact: true })
    .check();
  await page.getByRole("button", { name: "Done", exact: true }).click();
  await page
    .getByRole("button", { name: "Choose milestone", exact: true })
    .click();
  await page.getByRole("radio", { name: "Release", exact: true }).check();
  await page.getByRole("button", { name: "Done", exact: true }).click();
}

test("an issue opened from a milestone inherits it through template selection and reload", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "issues", "none");
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/issues/templates",
    (route) =>
      route.fulfill({
        json: {
          ...emptyIssueTemplates,
          items: [
            {
              file: "work.md",
              name: "Planned work",
              description: "Describe the work",
              title: "[Work] ",
              content: { format: "markdown", body: "## Plan\n" },
              labels: [],
              assignees: [],
              grant: null,
            },
          ],
          contact_links: [
            { name: "Support", about: "Get help", url: "https://example.test" },
          ],
        },
      }),
  );
  await page.goto("/team/project/milestones/1");
  await page.getByRole("button", { name: "New issue", exact: true }).click();
  await page.getByRole("link", { name: "Use Planned work" }).click();
  const metadata = page.getByRole("complementary", {
    name: "Initial metadata",
  });
  await expect(metadata).toBeVisible();
  await expect(metadata).toContainText("Release");
  await expect(
    page.getByRole("textbox", { name: "Title", exact: true }),
  ).toHaveValue("[Work] ");
  await page.getByRole("link", { name: "Back to issue templates" }).click();
  await page.getByRole("link", { name: "Open blank issue" }).click();
  await page.reload();
  await expect(metadata).toContainText("Release");
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Milestone work");
  await page.getByRole("button", { name: "Create issue", exact: true }).click();
  await expect(page).toHaveURL(/\/issues\/2$/);
  expect(state.writes[0].metadata.milestone).toBe(1);
  await expect(
    page.getByRole("complementary", { name: "Metadata", exact: true }),
  ).toContainText("Release");
});

test("the inherited milestone can be removed before creation", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "issues", "none");
  await page.goto("/team/project/issues/new?initial_milestone=1");
  await page
    .getByRole("button", { name: "Choose milestone", exact: true })
    .click();
  await expect(
    page.getByRole("radio", { name: "Release", exact: true }),
  ).toBeChecked();
  await page.getByRole("radio", { name: "No milestone", exact: true }).check();
  await page.getByRole("button", { name: "Done", exact: true }).click();
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Unassigned work");
  await page.getByRole("button", { name: "Create issue", exact: true }).click();
  await expect(page).toHaveURL(/\/issues\/2$/);
  expect(state.writes[0].metadata.milestone).toBeNull();
});

test("a failed milestone read blocks the draft until retry resolves it", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "issues", "none");
  let unavailable = true;
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/milestones/1",
    (route) =>
      unavailable
        ? route.fulfill({
            status: 404,
            json: {
              error: { code: "not_found", message: "Milestone not found" },
            },
          })
        : route.fallback(),
  );
  await page.goto("/team/project/issues/new?initial_milestone=1");
  await expect(page.getByRole("alert")).toContainText("Milestone not found");
  await expect(
    page.getByRole("button", { name: "Create issue", exact: true }),
  ).toHaveCount(0);
  expect(state.writes).toHaveLength(0);
  unavailable = false;
  await page.getByRole("button", { name: "Try again" }).click();
  await expect(
    page.getByRole("complementary", { name: "Initial metadata" }),
  ).toContainText("Release");
});

test("readers explicitly leave milestone context before creating an unassigned issue", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "issues", "none");
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/assignees",
    (route) => route.fulfill({ json: { items: [], can_manage: false } }),
  );
  await page.goto(
    "/team/project/issues/new?initial_milestone=1&template=blank",
  );
  await expect(page.getByRole("alert")).toContainText(
    "Triage access is required",
  );
  await expect(
    page.getByRole("button", { name: "Create issue", exact: true }),
  ).toHaveCount(0);
  await page
    .getByRole("link", { name: "Create an issue without a milestone" })
    .click();
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Reader report");
  await page.getByRole("button", { name: "Create issue", exact: true }).click();
  await expect(page).toHaveURL(/\/issues\/2$/);
  expect(state.writes[0].metadata.milestone).toBeNull();
});

for (const width of [1280, 375]) {
  for (const dark of [false, true]) {
    test(`creation metadata layout at ${width}px in ${dark ? "dark" : "light"} theme`, async ({
      page,
    }, testInfo) => {
      await mockDiscussionCreation(page, "issues", "none");
      await page.setViewportSize({ width, height: 900 });
      const longTitle =
        "Release with a long milestone title andSupercalifragilisticexpialidociousUnbrokenTextThatMustWrap";
      await page.route(
        (url) => url.pathname === "/api/repos/team/project/milestones/1",
        (route) =>
          route.fulfill({
            json: {
              milestone: { number: 1, title: longTitle, state: "closed" },
              can_manage: true,
            },
          }),
      );
      await page.goto("/team/project/issues/new?initial_milestone=1");
      if (dark) await selectDarkTheme(page);
      const metadata = page.getByRole("complementary", {
        name: "Initial metadata",
      });
      await expect(metadata).toContainText(longTitle);
      const picker = page.getByRole("button", {
        name: "Choose labels",
        exact: true,
      });
      await picker.focus();
      await page.keyboard.press("Enter");
      await expect(
        page.getByRole("textbox", { name: "Filter labels" }),
      ).toBeFocused();
      await page.getByRole("checkbox", { name: "bug", exact: true }).check();
      await page.keyboard.press("Escape");
      await expect(picker).toBeFocused();
      await expect(metadata).toContainText("bug");
      const box = (await metadata.boundingBox())!;
      const title = (await page
        .getByRole("textbox", { name: "Title", exact: true })
        .boundingBox())!;
      const submit = (await page
        .getByRole("button", { name: "Create issue", exact: true })
        .boundingBox())!;
      if (width < 600) {
        expect(box.y).toBeGreaterThan(title.y + title.height);
        expect(submit.y).toBeGreaterThanOrEqual(box.y + box.height);
      } else expect(box.x).toBeGreaterThan(title.x + title.width);
      expect(
        await page.evaluate(
          () => document.documentElement.scrollWidth <= window.innerWidth,
        ),
      ).toBe(true);
      await expectNoAccessibilityViolations(page);
      await page.screenshot({
        path: testInfo.outputPath("creation.png"),
        fullPage: true,
      });
    });
  }
}

test("a Markdown template prefills an editable issue and keeps the same submission on retry", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "issues", "lost");
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/issues/templates",
    (route) =>
      route.fulfill({
        json: {
          ...emptyIssueTemplates,
          source: { owner: "team", name: ".github" },
          blank_allowed: false,
          blank_maintainers_only: true,
          items: [
            {
              file: "feature.md",
              name: "Feature request",
              description: "Describe a change",
              title: "[Feature] ",
              content: { format: "markdown", body: "## Proposal\n" },
              labels: [],
              assignees: [],
              grant: null,
            },
          ],
          contact_links: [
            {
              name: "Support",
              about: "Ask a question",
              url: "https://support.example.test/",
            },
          ],
        },
      }),
  );
  await page.goto("/team/project/issues/new?template=blank");
  await expect(
    page.getByRole("heading", { name: "Choose how to open an issue" }),
  ).toBeVisible();
  await expect(
    page.getByRole("link", { name: "Open blank issue" }),
  ).toHaveCount(0);
  const provenance = page.getByRole("link", { name: ".github", exact: true });
  await expect(provenance).toHaveAttribute("href", "/team/.github");
  await expect(
    page.getByRole("link", { name: "Open Support in a new tab" }),
  ).toHaveAttribute("href", "https://support.example.test/");
  await page.getByRole("link", { name: "Use Feature request" }).click();
  await expect(provenance).toBeVisible();
  const title = page.getByRole("textbox", { name: "Title", exact: true });
  const description = page.getByRole("textbox", {
    name: "Description",
    exact: true,
  });
  await expect(title).toHaveValue("[Feature] ");
  await expect(description).toHaveValue("## Proposal\n");
  await title.fill("[Feature] Add a preview");
  await description.fill("## Proposal\n\nShow the preview before publishing.");
  await expectNoAccessibilityViolations(page);
  await page.getByRole("button", { name: "Create issue", exact: true }).click();
  const retry = page.getByRole("button", {
    name: "Retry original submission",
    exact: true,
  });
  await expect(retry).toBeVisible();
  await expect(description).toBeDisabled();
  await retry.click();
  await expect(
    page
      .getByRole("alert")
      .filter({ hasText: "Current context is unavailable" }),
  ).toBeVisible();
  await retry.click();
  await expect(page).toHaveURL(/\/issues\/2$/);
  expect(state.writes).toHaveLength(3);
  expect(state.writes[1]).toEqual(state.writes[0]);
  expect(state.writes[2]).toEqual(state.writes[0]);
  expect(state.effects()).toBe(1);
});

test("a YAML template validates required answers and posts the rendered issue body", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "issues", "lost");
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/issues/templates",
    (route) =>
      route.fulfill({
        json: {
          ...emptyIssueTemplates,
          items: [
            {
              file: "report.yml",
              name: "Report a problem",
              description: "Share reproduction details",
              title: "[Bug] A failure",
              content: {
                format: "form",
                fields: [
                  {
                    type: "markdown",
                    attributes: { value: "Include one reproducible example." },
                  },
                  {
                    type: "textarea",
                    attributes: {
                      label: "Summary",
                      description: "Describe the failure.",
                    },
                    validations: { required: true },
                  },
                  {
                    type: "textarea",
                    attributes: { label: "Logs", render: "text" },
                    validations: { required: true },
                  },
                  {
                    type: "dropdown",
                    attributes: {
                      label: "Environments",
                      options: ["Desktop", "Web"],
                      multiple: true,
                      default: null,
                    },
                    validations: { required: false },
                  },
                  {
                    type: "checkboxes",
                    attributes: {
                      label: "Confirmation",
                      options: [
                        { label: "I reviewed the guide", required: true },
                      ],
                    },
                    validations: { required: false },
                  },
                ],
              },
              labels: [],
              assignees: [],
              grant: null,
            },
          ],
        },
      }),
  );
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/team/project/issues/new");
  await selectDarkTheme(page);
  await page.getByRole("link", { name: "Use Report a problem" }).click();
  const submit = page.getByRole("button", {
    name: "Create issue",
    exact: true,
  });
  await expect(submit).toBeDisabled();
  await expect(
    page.getByRole("status").filter({ hasText: "to create this issue" }),
  ).toHaveText("Complete Summary, Logs, Confirmation to create this issue.");
  // Markdown answers get their own editor; code-rendered answers stay plain.
  const summary = page.getByRole("textbox", { name: "Summary (required)" });
  await expect(summary).toHaveAccessibleDescription(/^Describe the failure\./);
  await expect(page.getByRole("tab", { name: "Preview" })).toHaveCount(1);
  await summary.fill("**Broken** after upgrade");
  await page.getByRole("tab", { name: "Preview" }).click();
  await expect(page.locator(".editor-preview strong")).toHaveText("Broken");
  await page.getByRole("tab", { name: "Write" }).click();
  await page
    .getByRole("textbox", { name: "Logs (required)" })
    .fill("a ``` fenced fragment");
  await page.getByRole("checkbox", { name: "Web", exact: true }).check();
  await expect(submit).toBeDisabled();
  await page
    .getByRole("checkbox", { name: "I reviewed the guide Required" })
    .check();
  await page.reload();
  await expect(summary).toHaveValue("**Broken** after upgrade");
  await expect(
    page.getByRole("textbox", { name: "Logs (required)" }),
  ).toHaveValue("a ``` fenced fragment");
  await expect(
    page.getByRole("checkbox", { name: "Web", exact: true }),
  ).toBeChecked();
  await expect(
    page.getByRole("checkbox", { name: "I reviewed the guide Required" }),
  ).toBeChecked();
  await expectNoAccessibilityViolations(page);
  await submit.click();
  await expect(
    page.getByRole("button", { name: "Retry original submission" }),
  ).toBeVisible();
  expect(state.writes[0].body).toBe(
    "### Summary\n\n**Broken** after upgrade\n\n### Logs\n\n````text\na ``` fenced fragment\n````\n\n### Environments\n\nWeb\n\n### Confirmation\n\n- [x] I reviewed the guide",
  );
});

for (const kind of ["issues", "pulls"] as const) {
  test(`${kind}: creation includes metadata and recovers the original frozen intent after lost replies`, async ({
    page,
  }) => {
    const state = await mockDiscussionCreation(page, kind, "lost");
    if (kind === "pulls")
      await page.setViewportSize({ width: 390, height: 844 });
    await page.goto(
      `/team/project/${kind === "issues" ? "issues/new" : "compare"}`,
    );
    if (kind === "pulls") await selectDarkTheme(page);
    await page
      .getByRole("textbox", { name: "Title", exact: true })
      .fill("Create with metadata");
    await page
      .getByRole("textbox", { name: "Description", exact: true })
      .fill("Original creation body");
    const editor = page.locator(".discussion-editor");
    const header = editor.locator(".editor-header");
    const tabs = editor.getByRole("tablist");
    const headerBefore = await header.boundingBox();
    const tabsBefore = await tabs.boundingBox();
    const heightBefore = (await editor.boundingBox())!.height;
    await editor.getByRole("tab", { name: "Preview", exact: true }).click();
    expect(await header.boundingBox()).toEqual(headerBefore);
    expect(await tabs.boundingBox()).toEqual(tabsBefore);
    expect((await editor.boundingBox())!.height).toBe(heightBefore);
    await expect(editor.getByRole("toolbar")).toHaveCount(0);
    await expect(
      editor.getByRole("tabpanel", { name: "Preview" }),
    ).toContainText("Original creation body");
    await editor.getByRole("tab", { name: "Write", exact: true }).click();
    await expect(
      editor.getByRole("textbox", { name: "Description" }),
    ).toHaveValue("Original creation body");
    await chooseMetadata(page);
    const submit = page.getByRole("button", {
      name: kind === "issues" ? "Create issue" : "Create pull request",
      exact: true,
    });
    await expectNoAccessibilityViolations(page);
    await submit.click();
    const retry = page.getByRole("button", {
      name: "Retry original submission",
      exact: true,
    });
    await expect(retry).toBeVisible();
    await expect(
      page.getByRole("textbox", { name: "Title", exact: true }),
    ).toBeDisabled();
    await expect(
      page.getByRole("button", { name: "Choose labels", exact: true }),
    ).toBeDisabled();
    await retry.click();
    await expect(
      page
        .getByRole("alert")
        .filter({ hasText: "Current context is unavailable" }),
    ).toBeVisible();
    await expect(
      page.getByRole("button", { name: "Review inputs", exact: true }),
    ).toHaveCount(0);
    await retry.click();
    await expect(page).toHaveURL(
      new RegExp(`/team/project/${kind === "issues" ? "issues" : "pull"}/2$`),
    );
    const metadata = page.getByRole("complementary", {
      name: "Metadata",
      exact: true,
    });
    await expect(metadata).toContainText("bug");
    await expect(metadata).toContainText("Local operator");
    await expect(metadata).toContainText("Release");
    expect(state.writes).toHaveLength(3);
    expect(state.writes[1]).toEqual(state.writes[0]);
    expect(state.writes[2]).toEqual(state.writes[0]);
    expect(state.effects()).toBe(1);
    await page.reload();
    await expect(metadata).toContainText("Release");
  });
  test(`${kind}: a proven rejection requires input review and a fresh creation ID`, async ({
    page,
  }) => {
    const state = await mockDiscussionCreation(page, kind, "rejected");
    await page.goto(
      `/team/project/${kind === "issues" ? "issues/new" : "compare"}`,
    );
    await page
      .getByRole("textbox", { name: "Title", exact: true })
      .fill("Review initial choices");
    await chooseMetadata(page);
    const submit = page.getByRole("button", {
      name: kind === "issues" ? "Create issue" : "Create pull request",
      exact: true,
    });
    await submit.click();
    await page
      .getByRole("button", { name: "Review inputs", exact: true })
      .click();
    await expect(
      page.getByRole("textbox", { name: "Title", exact: true }),
    ).toBeEnabled();
    await submit.click();
    await expect(page).toHaveURL(/\/2$/);
    expect(state.writes[0].request_id).not.toBe(state.writes[1].request_id);
    expect(state.effects()).toBe(1);
  });
}

for (const kind of ["issues", "pulls"] as const) {
  test(`${kind}: an edited draft survives reload before submission`, async ({
    page,
  }) => {
    const state = await mockDiscussionCreation(page, kind, "none");
    await page.goto(
      `/team/project/${kind === "issues" ? "issues/new" : "compare"}`,
    );
    await page
      .getByRole("textbox", { name: "Title", exact: true })
      .fill("Retained draft");
    await page
      .getByRole("textbox", { name: "Description", exact: true })
      .fill("Retained description");
    await chooseMetadata(page);
    await page.reload();
    await expect(
      page.getByRole("textbox", { name: "Title", exact: true }),
    ).toHaveValue("Retained draft");
    await expect(
      page.getByRole("textbox", { name: "Description", exact: true }),
    ).toHaveValue("Retained description");
    await expect(
      page.getByRole("complementary", { name: "Initial metadata" }),
    ).toContainText("Release");
    expect(state.writes).toHaveLength(0);
  });
  test(`${kind}: reload recovers the exact committed submission after a lost reply`, async ({
    page,
  }) => {
    const state = await mockDiscussionCreation(page, kind, "lost");
    await page.goto(
      `/team/project/${kind === "issues" ? "issues/new" : "compare"}`,
    );
    await page
      .getByRole("textbox", { name: "Title", exact: true })
      .fill("Retained original submission");
    await page
      .getByRole("textbox", { name: "Description", exact: true })
      .fill("Retained original body");
    await chooseMetadata(page);
    await page
      .getByRole("button", {
        name: kind === "issues" ? "Create issue" : "Create pull request",
        exact: true,
      })
      .click();
    await expect(
      page.getByRole("button", {
        name: "Retry original submission",
        exact: true,
      }),
    ).toBeVisible();
    await page.reload();
    await expect(
      page.getByRole("button", {
        name: "Retry original submission",
        exact: true,
      }),
    ).toBeVisible();
    await expect(
      page.getByRole("textbox", { name: "Title", exact: true }),
    ).toBeDisabled();
    await page
      .getByRole("button", { name: "Retry original submission", exact: true })
      .click();
    await expect(
      page
        .getByRole("alert")
        .filter({ hasText: "Current context is unavailable" }),
    ).toBeVisible();
    await page
      .getByRole("button", { name: "Retry original submission", exact: true })
      .click();
    await expect(page).toHaveURL(/\/2$/);
    expect(state.writes).toHaveLength(3);
    expect(state.writes[1]).toEqual(state.writes[0]);
    expect(state.writes[2]).toEqual(state.writes[0]);
    expect(state.effects()).toBe(1);
  });
}

for (const kind of ["issues", "pulls"] as const) {
  test(`${kind}: blocked draft storage prevents HTTP and keeps the form editable`, async ({
    page,
  }) => {
    const state = await mockDiscussionCreation(page, kind, "none");
    await page.addInitScript(() => {
      const set = Storage.prototype.setItem;
      Storage.prototype.setItem = function (key, value) {
        if (key.startsWith("crab.discussions.creation.v1:"))
          throw new DOMException("Storage denied", "SecurityError");
        return set.call(this, key, value);
      };
    });
    await page.goto(
      `/team/project/${kind === "issues" ? "issues/new" : "compare"}`,
    );
    const title = page.getByRole("textbox", { name: "Title", exact: true });
    await title.fill("Copyable unsaved input");
    await page
      .getByRole("button", {
        name: kind === "issues" ? "Create issue" : "Create pull request",
        exact: true,
      })
      .click();
    await expect(title).toBeEditable();
    await expect(title).toHaveValue("Copyable unsaved input");
    await expect(
      page.getByRole("alert").filter({ hasText: "Storage denied" }),
    ).toBeVisible();
    expect(state.writes).toHaveLength(0);
  });
  test(`${kind}: blocked prepared checkpoint does not strand an unsent write as uncertain`, async ({
    page,
  }) => {
    const state = await mockDiscussionCreation(page, kind, "none");
    await page.addInitScript(() => {
      const set = Storage.prototype.setItem;
      Storage.prototype.setItem = function (key, value) {
        if (
          key.startsWith("crab.discussions.creation.v1:") &&
          value.includes('"prepared":')
        )
          throw new DOMException(
            "Prepared checkpoint denied",
            "QuotaExceededError",
          );
        return set.call(this, key, value);
      };
    });
    await page.goto(
      `/team/project/${kind === "issues" ? "issues/new" : "compare"}`,
    );
    const title = page.getByRole("textbox", { name: "Title", exact: true });
    await title.fill("Not sent");
    await page
      .getByRole("button", {
        name: kind === "issues" ? "Create issue" : "Create pull request",
        exact: true,
      })
      .click();
    await expect(
      page.getByRole("alert").filter({ hasText: "Prepared checkpoint denied" }),
    ).toBeVisible();
    await expect(title).toBeEditable();
    await page.reload();
    await expect(title).toBeEditable();
    await expect(title).toHaveValue("Not sent");
    await expect(
      page.getByRole("button", {
        name: "Retry original submission",
        exact: true,
      }),
    ).toHaveCount(0);
    expect(state.writes).toHaveLength(0);
  });
  test(`${kind}: a prepared uncertain write stays locked when recovery storage fails`, async ({
    page,
  }) => {
    const state = await mockDiscussionCreation(page, kind, "lost");
    await page.goto(
      `/team/project/${kind === "issues" ? "issues/new" : "compare"}`,
    );
    await page
      .getByRole("textbox", { name: "Title", exact: true })
      .fill("Already possibly created");
    await page
      .getByRole("button", {
        name: kind === "issues" ? "Create issue" : "Create pull request",
        exact: true,
      })
      .click();
    await expect(
      page.getByRole("button", {
        name: "Retry original submission",
        exact: true,
      }),
    ).toBeVisible();
    await page.evaluate(() => {
      const set = Storage.prototype.setItem;
      Storage.prototype.setItem = function (key, value) {
        if (key.startsWith("crab.discussions.creation.v1:"))
          throw new DOMException("Recovery denied", "SecurityError");
        return set.call(this, key, value);
      };
    });
    await page
      .getByRole("button", { name: "Retry original submission", exact: true })
      .click();
    await expect(
      page.getByRole("textbox", { name: "Title", exact: true }),
    ).toBeDisabled();
    await expect(
      page.getByRole("alert").filter({ hasText: "Recovery denied" }),
    ).toBeVisible();
    expect(state.writes).toHaveLength(1);
    expect(state.effects()).toBe(1);
  });
}
