import { expect, test } from "@playwright/test";
import { mockPullRequest } from "./pulls/fixture";

const mergeBase = "f".repeat(40);
const readmeHex = "README.md"
  .split("")
  .map((character) => character.charCodeAt(0).toString(16).padStart(2, "0"))
  .join("");
const guideHex = "docs/guide.md"
  .split("")
  .map((character) => character.charCodeAt(0).toString(16).padStart(2, "0"))
  .join("");

const middle = Array.from(
  { length: 7 },
  (_, index) => `stable line ${index}\n`,
).join("");

function content(oid: string, text: string | null, truncated = false) {
  return {
    oid,
    text,
    size: text?.length ?? 4096,
    mode: "100644",
    classification: "OrdinaryGit",
    text_truncated: truncated,
  };
}

function change(path: string, pathHex: string) {
  return {
    path,
    path_hex: pathHex,
    kind: "Modified",
    old: {
      path,
      path_hex: pathHex,
      kind: "Blob",
      oid: "c".repeat(40),
      mode: "100644",
    },
    new: {
      path,
      path_hex: pathHex,
      kind: "Blob",
      oid: "d".repeat(40),
      mode: "100644",
    },
  };
}

async function twoFileComparison(page: import("@playwright/test").Page) {
  await mockPullRequest(page);
  await page.route("**/api/repos/team/project/changes?**", (route) =>
    route.fulfill({
      json: {
        base: mergeBase,
        base_tip: "a".repeat(40),
        commit: "b".repeat(40),
        generation: 2,
        changes: [
          change("README.md", readmeHex),
          change("docs/guide.md", guideHex),
        ],
      },
    }),
  );
  await page.route("**/api/repos/team/project/diff?**", (route) => {
    const { searchParams } = new URL(route.request().url());
    const pathHex = searchParams.get("path_hex");
    const path = pathHex === guideHex ? "docs/guide.md" : "README.md";
    return route.fulfill({
      json: {
        base: mergeBase,
        commit: "b".repeat(40),
        path,
        old: content("c".repeat(40), `let value = 1;\n${middle}old result\n`),
        new: content("d".repeat(40), `let value=1;\n${middle}new result\n`),
      },
    });
  });
}

test("selecting a line opens the composer inline and keeps every draft", async ({
  page,
}) => {
  await twoFileComparison(page);
  await page.setViewportSize({ width: 1280, height: 900 });
  await page.goto("/team/project/pull/1/files");
  const composer = page.getByRole("form", {
    name: "Comment on selected lines",
  });
  const addition = (number: number) =>
    page
      .locator(".diff-panel")
      .first()
      .locator(
        `[data-column-number="${number}"][data-line-type="change-addition"]`,
      );
  await addition(1).click();
  await expect(composer).toHaveCount(1);
  expect(
    await composer.evaluate((node) => node.closest(".diff-panel") !== null),
  ).toBe(true);
  const box = (await composer.boundingBox())!;
  expect(box.y).toBeGreaterThan(0);
  expect(box.y).toBeLessThan(900);
  const draftEditor = composer.getByRole("textbox", {
    name: "Comment",
    exact: true,
  });
  await draftEditor.click();
  await draftEditor.pressSequentially("Retestable draft", { delay: 20 });
  await expect(draftEditor).toBeFocused();
  await addition(9).click();
  await expect(composer).toHaveCount(2);
  await expect(
    composer.first().getByRole("textbox", { name: "Comment", exact: true }),
  ).toHaveValue("Retestable draft");
  await expect(
    composer.getByRole("textbox", { name: "Comment", exact: true }).nth(1),
  ).toHaveValue("");
});

test("one display toolbar drives every diff and split is unavailable on mobile", async ({
  page,
}) => {
  await twoFileComparison(page);
  await page.setViewportSize({ width: 1280, height: 900 });
  await page.goto("/team/project/pull/1/files");
  await expect(page.locator(".diff-panel")).toHaveCount(2);
  await expect(
    page.locator('.diff-panel [aria-label="Diff layout"]'),
  ).toHaveCount(0);
  await page
    .getByRole("button", { name: "Diff settings", exact: true })
    .click();
  const layouts = page.getByRole("group", { name: "Diff layout" });
  await expect(layouts).toHaveCount(1);
  await page.getByRole("button", { name: "Unified", exact: true }).click();
  await expect(
    page.getByRole("button", { name: "Unified", exact: true }),
  ).toHaveAttribute("aria-pressed", "true");
  await page.reload();
  await page
    .getByRole("button", { name: "Diff settings", exact: true })
    .click();
  await expect(
    page.getByRole("button", { name: "Unified", exact: true }),
  ).toHaveAttribute("aria-pressed", "true");
  await page.keyboard.press("Escape");

  await page.setViewportSize({ width: 390, height: 844 });
  await page
    .getByRole("button", { name: "Diff settings", exact: true })
    .click();
  await expect(
    page.getByRole("button", { name: "Split", exact: true }),
  ).toBeDisabled();
  await expect(
    page.getByRole("button", { name: "Unified", exact: true }),
  ).toHaveAttribute("aria-pressed", "true");
});

test("mobile file selection scrolls the chosen diff into view", async ({
  page,
}) => {
  await twoFileComparison(page);
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/team/project/pull/1/files");
  const panel = page.locator(".diff-panel").nth(1);
  await expect(panel).not.toBeInViewport();
  await page.getByRole("treeitem", { name: "guide.md", exact: true }).click();
  await expect(panel).toBeInViewport();
  expect(await page.evaluate(() => window.scrollY)).toBeGreaterThan(0);
});

test("large text omits with a size message instead of claiming binary content", async ({
  page,
}) => {
  await mockPullRequest(page);
  await page.route("**/api/repos/team/project/diff?**", (route) =>
    route.fulfill({
      json: {
        base: mergeBase,
        commit: "b".repeat(40),
        path: "README.md",
        old: content("c".repeat(40), null, true),
        new: content("d".repeat(40), null, true),
      },
    }),
  );
  await page.goto("/team/project/pull/1/files");
  await expect(
    page.getByText("This file is too large to display in the diff."),
  ).toBeVisible();
  await expect(page.getByText("Binary content changed.")).toHaveCount(0);
  await expect(
    page
      .locator(".diff-content-omitted")
      .getByRole("link", { name: "Open the file at this revision" }),
  ).toHaveAttribute("href", `/team/project/blob/${"b".repeat(40)}/README.md`);
});

test("binary content keeps its own message and download link", async ({
  page,
}) => {
  await mockPullRequest(page);
  await page.route("**/api/repos/team/project/diff?**", (route) =>
    route.fulfill({
      json: {
        base: mergeBase,
        commit: "b".repeat(40),
        path: "README.md",
        old: content("c".repeat(40), null),
        new: content("d".repeat(40), null),
      },
    }),
  );
  await page.goto("/team/project/pull/1/files");
  await expect(page.getByText("Binary content changed.")).toBeVisible();
  await expect(
    page.getByText("This file is too large to display in the diff."),
  ).toHaveCount(0);
});

test("view file uses the parent revision and byte path of a deleted file", async ({
  page,
}) => {
  await mockPullRequest(page);
  await page.route("**/api/repos/team/project/changes?**", (route) =>
    route.fulfill({
      json: {
        base: mergeBase,
        base_tip: "a".repeat(40),
        commit: "b".repeat(40),
        changes: [
          {
            ...change("docs/old file.md", "646f63732f6f6c642066696c652e6d64"),
            kind: "Deleted",
            new: null,
          },
        ],
      },
    }),
  );
  await page.goto("/team/project/pull/1/files");
  await expect(
    page.getByRole("link", { name: "View file docs/old file.md" }),
  ).toHaveAttribute(
    "href",
    `/team/project/blob/${mergeBase}/docs/old%20file.md`,
  );
});
