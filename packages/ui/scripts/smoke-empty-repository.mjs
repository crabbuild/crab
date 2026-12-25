// Run against a disposable local server with a fresh catalog.
import { chromium, expect } from "@playwright/test";
const browser = await chromium.launch();
try {
  const page = await browser.newPage({
    baseURL: `http://127.0.0.1:${process.env.CRAB_SERVER_PORT ?? 8788}`,
  });
  page.setDefaultTimeout(30000);
  const button = (name) =>
    page.getByRole("button", { name, exact: true }).click();
  async function create(name, action) {
    await page.goto("/-/repositories/new");
    await page.locator("#new-repository-name").fill(name);
    await button("Create repository");
    await page.waitForURL("/local/" + name);
    await expect(page.getByText("This repository is empty")).toBeVisible();
    await expect(page.locator("pre").first()).toContainText(
      "/git/local/" + name + ".git",
    );
    await page.getByRole("link", { name: action, exact: true }).click();
  }
  async function commit(message) {
    await expect(page.getByText("First commit on main")).toBeVisible();
    await page.getByLabel("Commit message").fill(message);
    const response = page.waitForResponse(
      (r) =>
        r.request().method() === "POST" &&
        /\/(contents|uploads)$/.test(new URL(r.url()).pathname),
    );
    await button("Commit changes");
    const saved = await response;
    expect(saved.ok(), "First commit returned HTTP " + saved.status()).toBe(
      true,
    );
  }
  await create("first-readme", "Create README");
  await expect(page.getByLabel("File name")).toHaveValue("README.md");
  await page.getByLabel("File content").fill("# Written in Crab");
  await button("Commit changes…");
  await commit("Start the guide");
  await page.waitForURL(/\/blob\/main\/README\.md$/);
  await page.reload();
  await expect(
    page.getByRole("heading", { name: "Written in Crab" }),
  ).toBeVisible();

  await create("first-upload", "Upload files");
  await page.getByLabel("Choose files to upload").setInputFiles(
    ["one", "two"].map((name) => ({
      name: name + ".txt",
      mimeType: "text/plain",
      buffer: Buffer.from(name + "\n"),
    })),
  );
  await commit("Upload two files");
  await page
    .getByRole("link", { name: "two.txt", exact: true })
    .first()
    .waitFor();
  await page.reload();
  await expect(
    page.getByRole("link", { name: "one.txt", exact: true }).first(),
  ).toBeVisible();
  console.log(
    "Verified browser initialization by README and multi-file upload",
  );
} finally {
  await browser.close();
}
