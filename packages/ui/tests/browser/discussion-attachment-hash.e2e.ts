import { expect, test, type Page } from "@playwright/test";
import { mockDiscussionCreation } from "./discussion-creation-fixture";

declare global {
  interface Window {
    __crabAttachmentHashGate?: {
      held: number;
      terminated: number;
      hold: () => void;
      release: () => void;
    };
  }
}

async function installHashGate(page: Page) {
  await page.addInitScript(() => {
    const OriginalWorker = window.Worker;
    let holding = false;
    const delayed: Array<() => void> = [];
    const gate = {
      held: 0,
      terminated: 0,
      hold: () => {
        holding = true;
      },
      release: () => {
        holding = false;
        const messages = delayed.splice(0);
        gate.held = 0;
        for (const deliver of messages) deliver();
      },
    };
    // Hold delivery of real WebCrypto results, never manufacture a digest or
    // successful API reply. Release can deliver an already-cancelled result late.
    window.Worker = class extends OriginalWorker {
      private readonly hashing: boolean;
      private listener: Worker["onmessage"] = null;
      constructor(url: string | URL, options?: WorkerOptions) {
        super(url, options);
        this.hashing = options?.name === "Crab file SHA256";
      }
      override get onmessage() {
        return this.listener;
      }
      override set onmessage(listener: Worker["onmessage"]) {
        this.listener = listener;
        super.onmessage = (event) => {
          const deliver = () => listener?.call(this, event);
          if (this.hashing && holding) {
            delayed.push(deliver);
            gate.held = delayed.length;
          } else deliver();
        };
      }
      override terminate() {
        if (this.hashing) gate.terminated++;
        super.terminate();
      }
    };
    window.__crabAttachmentHashGate = gate;
  });
}
async function openModal(page: Page) {
  await page.goto("/team/project/pull/1");
  await page.getByRole("button", { name: "Create new", exact: true }).click();
  await page.getByRole("menuitem", { name: "New issue", exact: true }).click();
  const chooser = page.getByRole("dialog", { name: "New issue", exact: true });
  if (await chooser.isVisible())
    await chooser.getByRole("button", { name: /team \/ project/ }).click();
  return page.getByRole("dialog", { name: "Create new issue in team/project" });
}

test("Create more retires the initial hash before any attachment manifest exists", async ({
  page,
}) => {
  await installHashGate(page);
  const state = await mockDiscussionCreation(page, "issues", "none");
  let uploads = 0;
  await page.route("**/discussion-attachments?*", (route) => {
    uploads++;
    return route.abort("failed");
  });
  const modal = await openModal(page);
  const editor = modal.getByRole("textbox", {
    name: "Add a description",
    exact: true,
  });
  await editor.evaluate((element) => {
    element.dataset.hashOwner = "same-mounted-editor";
  });
  await modal
    .getByRole("textbox", { name: /Add a title/ })
    .fill("First plain issue");
  await editor.fill("Plain body confirmed before hashing finishes");
  await modal.getByLabel("Create more", { exact: true }).check();
  await page.evaluate(() => window.__crabAttachmentHashGate!.hold());
  const picker = page.waitForEvent("filechooser");
  await modal
    .getByRole("button", { name: "Attach files", exact: true })
    .click();
  await (
    await picker
  ).setFiles({
    name: "old-selection.txt",
    mimeType: "text/plain",
    buffer: Buffer.from("old selection"),
  });
  await expect
    .poll(() => page.evaluate(() => window.__crabAttachmentHashGate!.held))
    .toBe(1);
  expect(uploads).toBe(0);
  await modal.getByRole("button", { name: /^Create/ }).click();
  await expect.poll(() => state.writes.length).toBe(1);
  await expect(modal.getByRole("textbox", { name: /Add a title/ })).toHaveValue(
    "",
  );
  await expect(editor).toHaveAttribute(
    "data-hash-owner",
    "same-mounted-editor",
  );
  await editor.fill("New draft text");
  await expect
    .poll(() =>
      page.evaluate(() => window.__crabAttachmentHashGate!.terminated),
    )
    .toBeGreaterThan(0);
  await page.evaluate(() => window.__crabAttachmentHashGate!.release());
  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(resolve)),
  );
  await expect(editor).toHaveValue("New draft text");
  expect(uploads).toBe(0);
  const raw = await page.evaluate(
    () =>
      Object.entries(sessionStorage).find(([key]) =>
        key.startsWith("crab.discussions.creation."),
      )?.[1],
  );
  const saved = JSON.parse(raw!);
  expect(saved.draft.body).toBe("New draft text");
  expect(saved.attachments ?? []).toEqual([]);
  expect(raw).not.toContain("old-selection.txt");
});

test("typing and another upload acknowledgement preserve the same draft's held hash", async ({
  page,
}) => {
  await installHashGate(page);
  await mockDiscussionCreation(page, "issues", "none");
  const uploads: string[] = [];
  let finishFirst = () => {};
  await page.route("**/discussion-attachments?*", async (route) => {
    const url = new URL(route.request().url());
    const name = url.searchParams.get("name")!;
    uploads.push(name);
    if (name === "a.txt")
      await new Promise<void>((resolve) => {
        finishFirst = resolve;
      });
    return route.fulfill({
      json: {
        url: `/api/discussion-attachments/00000000-0000-4000-8000-000000000099/${url.searchParams.get("id")}`,
        name,
        inline: false,
      },
    });
  });
  await page.goto("/team/project/issues/new");
  const editor = page.getByRole("textbox", {
    name: "Description",
    exact: true,
  });
  let picker = page.waitForEvent("filechooser");
  await page.getByRole("button", { name: "Attach files", exact: true }).click();
  await (
    await picker
  ).setFiles({
    name: "a.txt",
    mimeType: "text/plain",
    buffer: Buffer.from("alpha"),
  });
  await expect.poll(() => uploads.length).toBe(1);
  await page.evaluate(() => window.__crabAttachmentHashGate!.hold());
  picker = page.waitForEvent("filechooser");
  await page.getByRole("button", { name: "Attach files", exact: true }).click();
  await (
    await picker
  ).setFiles({
    name: "c.txt",
    mimeType: "text/plain",
    buffer: Buffer.from("charlie"),
  });
  await expect
    .poll(() => page.evaluate(() => window.__crabAttachmentHashGate!.held))
    .toBe(1);
  await editor.fill(`Latest authored text\n\n${await editor.inputValue()}`);
  finishFirst();
  await expect(editor).toHaveValue(
    /Latest authored text.*\[a\.txt\]\(\/api\/discussion-attachments/s,
  );
  expect(uploads).toEqual(["a.txt"]);
  await page.evaluate(() => window.__crabAttachmentHashGate!.release());
  await expect.poll(() => uploads.length).toBe(2);
  await expect(editor).toHaveValue(
    /Latest authored text.*\[a\.txt\].*\[c\.txt\]/s,
  );
  expect(uploads).toEqual(["a.txt", "c.txt"]);
});
