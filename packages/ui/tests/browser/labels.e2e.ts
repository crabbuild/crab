import { conversationPage } from "./conversation";
import { emptyReactions, fulfillIdleReads } from "./fixtures";
import { expect, test } from "@playwright/test";
import {
  expectNoAccessibilityViolations,
  selectDarkTheme,
} from "./accessibility";

test("repository metadata can be managed and assigned to an issue", async ({
  page,
}) => {
  let labels: Array<Record<string, unknown>> = [];
  let selected: number[] = [];
  let assigned: string[] = [];
  let issueVersion = 1;
  await page.route("**/api/**", async (route) => {
    if (await fulfillIdleReads(route)) return;
    const request = route.request();
    const path = new URL(request.url()).pathname;
    if (path.endsWith("/issues/pins") && request.method() === "GET")
      return route.fulfill({
        json: { version: 0, items: [], can_manage: true },
      });
    if (path.endsWith("/conversation")) return conversationPage(route);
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
    if (path === "/api/session")
      return route.fulfill({
        json: {
          authenticated: true,
          mode: "local",
          user: null,
          csrf: null,
        },
      });
    if (path === "/api/repos")
      return route.fulfill({
        json: {
          repositories: [
            {
              id: "00000000-0000-4000-8000-000000000099",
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
        },
      });
    if (path === "/api/repos/team/project/labels") {
      if (request.method() === "POST") {
        const input = request.postDataJSON() as Record<string, unknown>;
        labels = [
          {
            id: 1,
            name: input.name,
            color: input.color,
            description: input.description,
            version: 1,
            created_at: 1_700_000_000_000,
            updated_at: 1_700_000_000_000,
          },
        ];
        return route.fulfill({ status: 201, json: labels[0] });
      }
      return route.fulfill({
        json: { items: labels, can_manage: true, can_delete: true },
      });
    }
    if (path === "/api/repos/team/project/assignees")
      return route.fulfill({
        json: {
          items: [
            {
              id: "00000000-0000-4000-8000-000000000001",
              name: "Local operator",
              profile: null,
            },
            {
              id: "00000000-0000-4000-8000-000000000002",
              name: "Repository maintainer",
              profile: {
                id: "00000000-0000-4000-8000-000000000002",
                handle: "maintainer",
                name: "Repository maintainer",
              },
            },
          ],
          can_manage: true,
        },
      });
    if (path === "/api/repos/team/project/labels/1") {
      if (request.method() === "DELETE") {
        labels = [];
        return route.fulfill({ status: 204 });
      }
      const input = request.postDataJSON() as Record<string, unknown>;
      labels = [
        {
          ...labels[0],
          ...input,
          version: 2,
          updated_at: 1_700_000_010_000,
        },
      ];
      return route.fulfill({ json: labels[0] });
    }
    if (path === "/api/repos/team/project/issues/1") {
      if (request.method() === "PATCH") {
        const input = request.postDataJSON() as {
          version: number;
          label_ids?: number[];
          assignee_ids?: string[];
        };
        if (input.label_ids) selected = input.label_ids;
        if (input.assignee_ids) assigned = input.assignee_ids;
        issueVersion += 1;
      }
      return route.fulfill({
        json: {
          number: 1,
          author: { name: "Alice", profile: null },
          title: "Needs triage",
          body: "Please investigate.",
          state: "open",
          version: issueVersion,
          reactions: emptyReactions(),
          created_at: 1_700_000_000_000,
          updated_at: 1_700_000_000_000,
          can_edit: true,
          can_close: true,
          can_label: true,
          can_assign: true,
          labels: labels.filter((label) =>
            selected.includes(label.id as number),
          ),
          assignees: [
            {
              id: "00000000-0000-4000-8000-000000000001",
              name: "Local operator",
              profile: null,
            },
            {
              id: "00000000-0000-4000-8000-000000000002",
              name: "Repository maintainer",
              profile: {
                id: "00000000-0000-4000-8000-000000000002",
                handle: "maintainer",
                name: "Repository maintainer",
              },
            },
          ].filter((assignee) => assigned.includes(assignee.id)),
        },
      });
    }
    if (path === "/api/repos/team/project/issues/1/comments")
      return route.fulfill({ json: { items: [], next: null } });
    throw new Error(`Unexpected label request: ${request.method()} ${path}`);
  });

  await page.goto("/team/project/labels");
  await expect(
    page.getByRole("heading", { name: "No labels yet" }),
  ).toBeVisible();
  await expect(
    page.getByText(
      "Create a label above to categorize and filter issues and pull requests.",
    ),
  ).toBeVisible();
  await expectNoAccessibilityViolations(page);
  await page.getByLabel("Name", { exact: true }).fill("bug");

  // Pick color via interactive popover (predefined swatches + HSV sliders)
  await page.getByRole("button", { name: "Choose label color" }).click();
  const picker = page.getByRole("dialog", { name: "Label color picker" });
  await expect(picker).toBeVisible();
  await expect(
    picker.getByRole("slider", { name: "Color saturation and brightness" }),
  ).toBeVisible();
  const hueSlider = picker.getByRole("slider", { name: "Color hue" });
  await expect(hueSlider).toBeVisible();
  await expect(
    picker
      .getByRole("group", { name: "Predefined colors" })
      .getByRole("button"),
  ).toHaveCount(14);
  await expectNoAccessibilityViolations(page);

  const greenPreset = picker.getByRole("button", {
    name: "Green (#3fb950)",
    exact: true,
  });
  await greenPreset.click();
  await expect(greenPreset).toHaveAttribute("aria-pressed", "true");
  const colorInput = page.getByLabel("Color", { exact: true });
  await expect(colorInput).toHaveValue("3fb950");

  await hueSlider.focus();
  await page.keyboard.press("ArrowRight");
  await expect(colorInput).not.toHaveValue("3fb950");

  await greenPreset.click();
  await expect(colorInput).toHaveValue("3fb950");
  await page.keyboard.press("Escape");

  await page
    .getByLabel("Description", { exact: true })
    .fill("Confirmed defect");
  await page.getByRole("button", { name: "Create label" }).click();
  await expect(page.getByText("bug", { exact: true })).toBeVisible();
  await expectNoAccessibilityViolations(page);
  await selectDarkTheme(page);

  await page.getByRole("button", { name: "Edit", exact: true }).click();
  const edit = page.locator(".label-row-edit");
  await expectNoAccessibilityViolations(page);
  await edit.getByRole("button", { name: "Choose label color" }).click();
  const editPicker = page.getByRole("dialog", { name: "Label color picker" });
  await editPicker
    .getByRole("button", { name: "Purple (#8250df)", exact: true })
    .click();
  await expect(edit.getByLabel("Color", { exact: true })).toHaveValue("8250df");
  await page.keyboard.press("Escape");
  await edit.getByLabel("Name", { exact: true }).fill("kind/bug");
  await edit.getByRole("button", { name: "Save changes" }).click();
  await expect(page.getByText("kind/bug", { exact: true })).toBeVisible();

  await page.goto("/team/project/issues/1");
  await page.getByLabel("Edit labels").click();
  const applyLabelsDialog = page.getByRole("dialog", { name: "Apply labels" });
  const labelBadge = applyLabelsDialog
    .locator(".discussion-label", { hasText: "kind/bug" })
    .first();
  await expect(labelBadge).toBeVisible();
  const widthDiff = await labelBadge.evaluate((badge) => {
    const range = document.createRange();
    range.selectNodeContents(badge);
    const textWidth = range.getBoundingClientRect().width;
    const style = getComputedStyle(badge);
    const horizontalPadding =
      parseFloat(style.paddingLeft) + parseFloat(style.paddingRight);
    return Math.abs(
      badge.getBoundingClientRect().width - (textWidth + horizontalPadding),
    );
  });
  expect(widthDiff).toBeLessThanOrEqual(2);
  await expectNoAccessibilityViolations(page);
  await page.getByRole("checkbox", { name: "kind/bug" }).check();
  await page.getByRole("button", { name: "Apply labels" }).click();
  const metadata = page.getByRole("complementary", { name: "Metadata" });
  await expect(metadata).toContainText("kind/bug");
  await expect(metadata).toContainText("No one assigned");
  await metadata.getByLabel("Edit assignees").click();
  await page.getByRole("checkbox", { name: "Repository maintainer" }).check();
  await page.getByRole("button", { name: "Apply assignees" }).click();
  await expect(
    metadata.getByRole("link", { name: "maintainer", exact: true }),
  ).toHaveAttribute("href", "/-/users/00000000-0000-4000-8000-000000000002");
  await expect(metadata.getByLabel("Edit assignees")).toBeFocused();
  await expect(metadata.getByLabel("Edit assignees")).toBeInViewport();
  await expectNoAccessibilityViolations(page);

  await page.goto("/team/project/labels");
  page.once("dialog", (dialog) => dialog.accept());
  await page.getByRole("button", { name: "Delete", exact: true }).click();
  await expect(
    page.getByRole("heading", { name: "No labels yet" }),
  ).toBeVisible();
  await expect(
    page.getByText(
      "Create a label above to categorize and filter issues and pull requests.",
    ),
  ).toBeVisible();
});
