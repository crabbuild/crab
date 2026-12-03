import { mockDiscussionCreation } from "./discussion-creation-fixture";
import { expect, test, type Locator } from "@playwright/test";
import { mockPullRequest } from "./pulls/fixture";

async function supplyFile(
  editor: Locator,
  method: "paste" | "drop",
  name: string,
) {
  await editor.evaluate(
    (input, { method, name }) => {
      const files = new DataTransfer();
      files.items.add(new File(["notes"], name, { type: "text/plain" }));
      const event =
        method === "paste"
          ? new ClipboardEvent("paste", {
              bubbles: true,
              cancelable: true,
              clipboardData: files,
            })
          : new DragEvent("drop", {
              bubbles: true,
              cancelable: true,
              dataTransfer: files,
            });
      input.dispatchEvent(event);
    },
    { method, name },
  );
}

test("attached files can be selected, pasted, dropped, retried, and posted", async ({
  page,
}) => {
  const fixture = await mockPullRequest(page);
  const files = new Map<string, string>();
  let saved: { title: string; body: string } | undefined;
  await page.route("**/api/repos/team/project/**", async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    if (url.pathname.endsWith("/discussion-attachments")) {
      const repo = request.headers()["x-crab-repository-id"];
      const id = url.searchParams.get("id");
      const name = url.searchParams.get("name")!;
      if (name === "clipboard.txt" && !files.has(name)) {
        files.set(name, id!);
        return route.fulfill({
          status: 503,
          json: { error: { message: "Try again" } },
        });
      }
      if (files.has(name)) expect(id).toBe(files.get(name));
      files.set(name, id!);
      return route.fulfill({
        json: {
          url: `/api/discussion-attachments/${repo}/${id}`,
          name,
          inline: name.endsWith(".png"),
        },
      });
    }
    if (url.pathname.endsWith("/issues") && request.method() === "POST") {
      saved = request.postDataJSON();
      return route.fulfill({
        status: 201,
        json: { ...fixture.pull(), ...saved, number: 2 },
      });
    }
    if (url.pathname.endsWith("/issues/2") && saved) {
      return route.fulfill({
        json: { ...fixture.pull(), ...saved, number: 2 },
      });
    }
    return route.fallback();
  });
  await page.route("**/api/discussion-attachments/**", (route) =>
    route.fulfill({
      status: 200,
      contentType: "image/png",
      body: Buffer.from(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAusB9Wl2n0AAAAAASUVORK5CYII=",
        "base64",
      ),
    }),
  );

  await page.goto("/team/project/issues/new");
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Attachment evidence");
  const editor = page.getByRole("textbox", {
    name: "Description",
    exact: true,
  });
  const picker = page.waitForEvent("filechooser");
  await page.getByRole("button", { name: "Attach files" }).click();
  await (
    await picker
  ).setFiles({
    name: "preview.png",
    mimeType: "image/png",
    buffer: Buffer.from("example"),
  });
  await expect(editor).toHaveValue(/!\[preview\.png\]/);
  await supplyFile(editor, "paste", "clipboard.txt");
  await expect(page.getByRole("alert")).toContainText(
    "clipboard.txt: Try again",
  );
  await page.getByRole("button", { name: "Retry", exact: true }).click();
  await supplyFile(editor, "drop", "dropped.txt");
  await expect(editor).toHaveValue(/\[clipboard\.txt\].*\n\n\[dropped\.txt\]/s);
  await page.getByRole("tab", { name: "Preview" }).click();
  const preview = page.getByRole("tabpanel", { name: "Preview" });
  await expect(preview.getByRole("img", { name: "preview.png" })).toBeVisible();
  await expect(
    preview.getByRole("link", { name: "dropped.txt" }),
  ).toHaveAttribute("href", new RegExp(files.get("dropped.txt")!));
  await page.getByRole("button", { name: "Create issue" }).click();
  await expect(page).toHaveURL(/\/issues\/2$/);
  await page.reload();
  await expect(page.getByRole("link", { name: "clipboard.txt" })).toBeVisible();
  expect(saved?.body).not.toContain("Uploading");
});

test("an attachment's delayed unauthorized reply cannot expire the session after its editor unmounts", async ({
  page,
}) => {
  await mockPullRequest(page);
  let finish = () => {};
  let started = false;
  let completed = false;
  await page.route(
    "**/api/repos/team/project/discussion-attachments?*",
    async (route) => {
      started = true;
      await new Promise<void>((resolve) => {
        finish = resolve;
      });
      await route.fulfill({
        status: 401,
        json: { error: { message: "Old sign-in" } },
      });
      completed = true;
    },
  );
  await page.goto("/team/project/issues/new");
  await page.evaluate(() => {
    const state = window as Window & { staleExpiryEvents?: number };
    state.staleExpiryEvents = 0;
    window.addEventListener("crab-session-expired", () => {
      state.staleExpiryEvents = (state.staleExpiryEvents ?? 0) + 1;
    });
  });
  const picker = page.waitForEvent("filechooser");
  await page.getByRole("button", { name: "Attach files" }).click();
  await (
    await picker
  ).setFiles({
    name: "held.txt",
    mimeType: "text/plain",
    buffer: Buffer.from("owned bytes"),
  });
  await expect.poll(() => started).toBe(true);
  await page
    .getByRole("link", { name: "Crab repositories", exact: true })
    .first()
    .click();
  await expect(page).toHaveURL("/");
  finish();
  await expect.poll(() => completed).toBe(true);
  await page.evaluate(
    () =>
      new Promise<void>((resolve) => requestAnimationFrame(() => resolve())),
  );
  await expect
    .poll(() =>
      page.evaluate(
        () =>
          (window as Window & { staleExpiryEvents?: number }).staleExpiryEvents,
      ),
    )
    .toBe(0);
});

test("creation attachment reload requires original bytes and replaces only its saved placeholder", async ({
  page,
}) => {
  await mockPullRequest(page);
  const requests: string[] = [];
  let lost = true;
  await page.route("**/discussion-attachments?*", async (route) => {
    const url = new URL(route.request().url());
    requests.push(url.search);
    expect(url.searchParams.get("size")).toBe("5");
    expect(url.searchParams.get("sha256")).toBe(
      "ab5aa97074c454a0632057e704220d9a6678fbf773a0a5806fc09b8173b07309",
    );
    if (lost) {
      lost = false;
      return route.abort("failed");
    }
    return route.fulfill({
      json: {
        url: `/api/discussion-attachments/00000000-0000-4000-8000-000000000099/${url.searchParams.get("id")}`,
        name: "notes.txt",
        inline: false,
      },
    });
  });
  await page.goto("/team/project/issues/new");
  const editor = page.getByRole("textbox", {
    name: "Description",
    exact: true,
  });
  await editor.fill("Keep this description");
  const picker = page.waitForEvent("filechooser");
  await page.getByRole("button", { name: "Attach files", exact: true }).click();
  await (
    await picker
  ).setFiles({
    name: "notes.txt",
    mimeType: "text/plain",
    buffer: Buffer.from("notes"),
  });
  await expect.poll(() => requests.length).toBe(1);
  await expect(editor).toHaveValue(/Uploading notes/);
  await page.reload();
  await expect(page.getByLabel("Reselect notes.txt")).toBeVisible();
  await page.getByLabel("Reselect notes.txt").setInputFiles({
    name: "notes.txt",
    mimeType: "text/plain",
    buffer: Buffer.from("other"),
  });
  await expect(
    page.getByRole("alert").filter({ hasText: "SHA256" }),
  ).toBeVisible();
  expect(requests).toHaveLength(1);
  await page.getByLabel("Reselect notes.txt").setInputFiles({
    name: "notes.txt",
    mimeType: "text/plain",
    buffer: Buffer.from("notes"),
  });
  await page.getByRole("button", { name: "Retry", exact: true }).click();
  await expect(editor).toHaveValue(
    /Keep this description\n\n\[notes\.txt\]\(\/api\/discussion-attachments/,
  );
  expect(requests[1]).toBe(requests[0]);
  expect(
    await page.evaluate(() =>
      Object.entries(sessionStorage)
        .filter(([key]) => key.startsWith("crab.discussions.creation."))
        .map(([, raw]) => raw)
        .join(),
    ),
  ).not.toMatch(/base64|blob:|lastModified/);
});

test("a ready attachment cannot replace edited text that no longer contains its original placeholder", async ({
  page,
}) => {
  await mockPullRequest(page);
  let finish = () => {};
  let received = false;
  await page.route("**/discussion-attachments?*", async (route) => {
    const url = new URL(route.request().url());
    received = true;
    await new Promise<void>((resolve) => {
      finish = resolve;
    });
    await route.fulfill({
      json: {
        url: `/api/discussion-attachments/00000000-0000-4000-8000-000000000099/${url.searchParams.get("id")}`,
        name: "notes.txt",
        inline: false,
      },
    });
  });
  await page.goto("/team/project/issues/new");
  const editor = page.getByRole("textbox", {
    name: "Description",
    exact: true,
  });
  const picker = page.waitForEvent("filechooser");
  await page.getByRole("button", { name: "Attach files", exact: true }).click();
  await (
    await picker
  ).setFiles({
    name: "notes.txt",
    mimeType: "text/plain",
    buffer: Buffer.from("notes"),
  });
  await expect.poll(() => received).toBe(true);
  await editor.fill("Newer authored text");
  finish();
  await expect(
    page.getByRole("alert").filter({ hasText: "original placeholder changed" }),
  ).toBeVisible();
  await expect(editor).toHaveValue("Newer authored text");
});

test("new creation waits for owned uploads without freezing an attempt, then submits the same draft", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "issues", "none");
  let finish = () => {};
  let received = false;
  await page.route("**/discussion-attachments?*", async (route) => {
    const url = new URL(route.request().url());
    received = true;
    await new Promise<void>((resolve) => {
      finish = resolve;
    });
    await route.fulfill({
      json: {
        url: `/api/discussion-attachments/00000000-0000-4000-8000-000000000099/${url.searchParams.get("id")}`,
        name: "notes.txt",
        inline: false,
      },
    });
  });
  await page.goto("/team/project/issues/new");
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Deferred issue");
  const editor = page.getByRole("textbox", {
    name: "Description",
    exact: true,
  });
  await editor.fill("Original authored text");
  const picker = page.waitForEvent("filechooser");
  await page.getByRole("button", { name: "Attach files", exact: true }).click();
  await (
    await picker
  ).setFiles({
    name: "notes.txt",
    mimeType: "text/plain",
    buffer: Buffer.from("notes"),
  });
  await expect.poll(() => received).toBe(true);
  await page.getByRole("button", { name: "Create issue", exact: true }).click();
  await expect(
    page
      .getByRole("alert")
      .filter({ hasText: "Wait for attachments to finish" }),
  ).toBeVisible();
  expect(state.writes).toHaveLength(0);
  await expect(editor).toBeEditable();
  const saved = await page.evaluate(
    () =>
      Object.entries(sessionStorage).find(([key]) =>
        key.startsWith("crab.discussions.creation."),
      )?.[1],
  );
  expect(JSON.parse(saved!).attempt).toBeUndefined();
  finish();
  await expect(editor).toHaveValue(
    /Original authored text.*\[notes\.txt\]\(\/api\/discussion-attachments/s,
  );
  await page.getByRole("button", { name: "Create issue", exact: true }).click();
  await expect.poll(() => state.writes.length).toBe(1);
  expect(state.writes[0].body).not.toContain("?uploading");
});

test("Create more retires an old upload even if its exact placeholder is copied into the same editor", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "issues", "none");
  let finish = () => {};
  let received = false;
  let replied = false;
  await page.route("**/discussion-attachments?*", async (route) => {
    const url = new URL(route.request().url());
    received = true;
    await new Promise<void>((resolve) => {
      finish = resolve;
    });
    await route.fulfill({
      json: {
        url: `/api/discussion-attachments/00000000-0000-4000-8000-000000000099/${url.searchParams.get("id")}`,
        name: "notes.txt",
        inline: false,
      },
    });
    replied = true;
  });
  await page.goto("/team/project/pull/1");
  await page.getByRole("button", { name: "Create new", exact: true }).click();
  await page.getByRole("menuitem", { name: "New issue", exact: true }).click();
  const chooser = page.getByRole("dialog", { name: "New issue", exact: true });
  if (await chooser.isVisible())
    await chooser.getByRole("button", { name: /team \/ project/ }).click();
  const modal = page.getByRole("dialog", {
    name: "Create new issue in team/project",
  });
  const editor = modal.getByRole("textbox", {
    name: "Add a description",
    exact: true,
  });
  await editor.evaluate((element) => {
    element.dataset.attachmentOwner = "original-mounted-editor";
  });
  await modal.getByRole("textbox", { name: /Add a title/ }).fill("First issue");
  await modal.getByLabel("Create more", { exact: true }).check();
  const picker = page.waitForEvent("filechooser");
  await modal
    .getByRole("button", { name: "Attach files", exact: true })
    .click();
  await (
    await picker
  ).setFiles({
    name: "notes.txt",
    mimeType: "text/plain",
    buffer: Buffer.from("notes"),
  });
  await expect.poll(() => received).toBe(true);
  const placeholder = await editor.inputValue();
  expect(placeholder).toContain("?uploading");
  await editor.fill("First issue without this upload");
  await modal.getByRole("button", { name: /^Create/ }).click();
  await expect.poll(() => state.writes.length).toBe(1);
  await expect(modal.getByRole("textbox", { name: /Add a title/ })).toHaveValue(
    "",
  );
  await expect(editor).toHaveAttribute(
    "data-attachment-owner",
    "original-mounted-editor",
  );
  await editor.fill(placeholder);
  finish();
  await expect.poll(() => replied).toBe(true);
  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(resolve)),
  );
  await expect(editor).toHaveValue(placeholder);
  const raw = await page.evaluate(
    () =>
      Object.entries(sessionStorage).find(([key]) =>
        key.startsWith("crab.discussions.creation."),
      )?.[1],
  );
  expect(JSON.parse(raw!).attachments ?? []).toEqual([]);
  await expect(
    modal.getByRole("list", { name: "Attachment uploads" }),
  ).toHaveCount(0);
});
