import { expect, test } from "@playwright/test";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { chooseSelect } from "../helpers/select";
import { desktopApp } from "./native-app";
import { call, packagedExecutable } from "./packaged-app";

type ListingProbe = typeof globalThis & { lists: number; release: () => void };

test("Explorer keeps the selected revision and file filters when the controls are hidden", async () => {
  test.setTimeout(60_000);
  const root = mkdtempSync(path.join(tmpdir(), "crab-explorer-"));
  const repo = path.join(root, "project");
  const home = path.join(root, "home");
  mkdirSync(repo);
  mkdirSync(home);
  const env = { ...process.env, HOME: home, USERPROFILE: home, CRAB_CACHE_DIR: path.join(root, "cache") };
  const git = (...args: string[]) => execFileSync("git", args, { cwd: repo, env });
  let app: Awaited<ReturnType<typeof desktopApp.launch>> | undefined;
  try {
    git("init", "-q", "--initial-branch=main");
    writeFileSync(path.join(repo, "notes.txt"), "one");
    writeFileSync(path.join(repo, "README.md"), "two");
    git("add", ".");
    git("-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "-qm", "Initial");
    git("tag", "preview");
    writeFileSync(path.join(repo, "notes-draft.txt"), "three");
    app = await desktopApp.launch({ executablePath: packagedExecutable(), args: ["--user-data-dir=" + path.join(root, "profile")], env });
    const page = await app.firstWindow();
    await page.getByRole("button", { name: "Skip", exact: true }).click();
    await page.getByRole("button", { name: "No thanks", exact: true }).click();
    expect(await page.evaluate(() => performance.getEntriesByType("resource")
      .some(entry => /\/monaco-[^/]+\.js$/.test(new URL(entry.name).pathname)))).toBe(false);

    // Hold the first real reply so explicit refreshes and watcher events
    // cannot hide a duplicate listing behind a fast local checkout.
    await app.evaluate(host => {
      type Handler = (...args: unknown[]) => unknown;
      const { registrations } = host as typeof host & { registrations: Map<string, Handler> };
      const rpc = registrations.get("crab:rpc");
      if (!rpc) throw new Error("Missing RPC registration");
      const probe = globalThis as ListingProbe;
      probe.lists = 0;
      const gate = new Promise<void>(resolve => { probe.release = resolve; });
      registrations.set("crab:rpc", async (event, method, params) => {
        const first = method === "list" && ++probe.lists === 1;
        const result = await rpc(event, method, params);
        if (first) await gate;
        return result;
      });
    });
    const handle = await call(page, "open_local", { repo_id: "explorer", path: repo });
    await page.evaluate(detail => window.dispatchEvent(new CustomEvent("crab:repo-opened", { detail })), { handle, path: repo });

    const files = page.getByRole("navigation", { name: "Files", exact: true });
    const toggle = files.getByRole("button", { name: /revision and filters/ });
    const revision = page.getByRole("combobox", { name: "Revision" });
    const filter = page.getByRole("textbox", { name: "Filter files" });
    const row = (file: string) => page.locator(`[role="treeitem"][data-item-path="${file}"]`);
    await expect(toggle).toHaveAttribute("aria-expanded", "false");
    await toggle.click();
    const refresh = page.getByRole("button", { name: "Refresh file tree", exact: true });
    await refresh.click();
    await refresh.click();
    await toggle.click();
    expect(await app.evaluate(() => {
      const probe = globalThis as ListingProbe;
      probe.release();
      return probe.lists;
    })).toBe(1);
    await expect.poll(() => app!.evaluate(() => (globalThis as ListingProbe).lists)).toBeGreaterThan(1);
    await expect(row("notes-draft.txt")).toBeVisible();
    await expect(toggle).toHaveAttribute("aria-expanded", "false");
    await expect(revision).toBeHidden();
    await expect(filter).toBeHidden();
    await expect(toggle).toBeInViewport();
    await page.screenshot({ path: test.info().outputPath("explorer-collapsed.png") });
    await toggle.press("Enter");
    await expect(page.getByRole("button", { name: "New File", exact: true })).toBeEnabled();
    await chooseSelect(revision, { label: "preview" });
    await filter.fill("notes");
    const tracked = page.getByRole("button", { name: "Tracked", exact: true });
    await tracked.click();
    await toggle.click();
    await expect(filter).toBeHidden();
    await expect(row("notes.txt")).toBeVisible();
    await expect(row("README.md")).toBeHidden();
    await expect(row("notes-draft.txt")).toBeHidden();
    await expect(toggle).toHaveAccessibleDescription(/preview.*notes.*tracked/);
    await page.screenshot({ path: test.info().outputPath("explorer-filtered.png") });
    await toggle.click();
    await expect(revision).toHaveText("preview");
    await expect(filter).toHaveValue("notes");
    await expect(tracked).toHaveAttribute("aria-pressed", "true");
    await page.screenshot({ path: test.info().outputPath("explorer-expanded.png") });
    await files.getByRole("button", { name: "Search", exact: true }).click();
    await expect(toggle).toHaveCount(0);
    await page.evaluate(() => window.dispatchEvent(new CustomEvent("crab:launcher", { detail: "files" })));
    const finder = page.getByPlaceholder("Go to file…");
    await finder.fill("notes.txt");
    await page.getByRole("option", { name: /notes\.txt/ }).click();
    await expect(page.locator(".monaco-editor .view-lines")).toContainText("one");
  } finally {
    await app?.close();
    rmSync(root, { recursive: true, force: true });
  }
});
