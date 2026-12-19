import { desktopApp, buildTerminalFixture } from "./native-app";
import { test, expect, type Page } from "@playwright/test";
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { tmpdir } from "node:os";
import * as path from "node:path";

const desktop = path.resolve(__dirname, "../..");


async function expectRenderedFont(page: Page) {
  // Inspect the actual renderer, not just options: a rejected canvas font
  // silently leaves WebGL glyphs at 10px sans-serif in a full-size cell grid.
  await expect.poll(() => page.evaluate(() =>
    Array.from(document.fonts.check("13px monospace") ? document.querySelectorAll("canvas") : [])
      .some(canvas => canvas.width > 0 && canvas.height > 0) &&
    performance.getEntriesByType("mark").some(({ name }) =>
      name.startsWith("glyph:") && name.includes(`${13 * devicePixelRatio}px`) && name.includes("monospace"))
  )).toBe(true);
}

test("real terminal components recover processes and nested layouts across owners and app replacement", async () => {
  test.setTimeout(90_000);
  const root = mkdtempSync(path.join(tmpdir(), "crab-term-e2e-"));
  await buildTerminalFixture(root);
  const args = ["--fixture-root", root];
  // This fixture proves daemon-owned processes survive renderer eviction and an app restart.
  const launch = (extra: string[] = []) => desktopApp.launch({
    executablePath: process.execPath, fixtureRoot: root,
    args: [...args, ...extra],
    env: { ...process.env, CRAB_PTY_MODE: "daemon" },
  });
  const oldRuntime = path.join(root, "old-runtime");
  const oldEntry = path.join(oldRuntime, "daemon/daemon-main.cjs");
  cpSync(path.join(desktop, "dist-services"), oldRuntime, { recursive: true });
  mkdirSync(path.join(oldRuntime, "node_modules"), { recursive: true });
  cpSync(path.join(desktop, "node_modules/node-pty"), path.join(oldRuntime, "node_modules/node-pty"), { recursive: true });
  symlinkSync(path.join(desktop, "node_modules/@aurigax-ai"), path.join(oldRuntime, "node_modules/@aurigax-ai"), process.platform === "win32" ? "junction" : "dir");
  let app = await launch(["--daemon-entry", oldEntry]);
  const proof = path.join(root, "foreground.jsonl");
  // A concurrent append may expose an empty file or an incomplete final line.
  const records = () => existsSync(proof) ? readFileSync(proof, "utf8").split("\n").slice(0, -1).map(line => JSON.parse(line)) : [];
  try {
    let page = await app.firstWindow();
    await expect(page.locator('[data-session-type="daemon"]:visible')).toHaveCount(1, { timeout: 15_000 });
    await expect(page.locator("textarea[aria-label='Terminal input']:visible")).toHaveCount(1);
    await expectRenderedFont(page);
    const quote = (value: string) => process.platform === "win32" ? `"${value}"` : `'${value.replace(/'/g, "'\\''")}'`;
    await page.locator("textarea[aria-label='Terminal input']:visible").first().focus();
    await page.keyboard.type([process.execPath, path.join(desktop, "tests/fixtures/terminal-recovery/agent.cjs"), proof].map(quote).join(" "));
    await page.keyboard.press("Enter");
    await expect.poll(() => records().find(value => value.input === "ready")?.pid).toBeTruthy();
    const pid = records()[0].pid;
    await page.getByRole("button", { name: "Split right", exact: false }).first().click();
    await expect(page.locator("textarea[aria-label='Terminal input']:visible")).toHaveCount(2);
    await page.getByRole("button", { name: "Split down", exact: false }).first().click();
    await expect(page.locator("textarea[aria-label='Terminal input']:visible")).toHaveCount(3);
    const handles = page.getByRole("separator");
    await handles.first().focus();
    await page.keyboard.press("ArrowLeft");
    await page.keyboard.press("ArrowLeft");
    await expect(handles.first()).toHaveAttribute("aria-valuenow", "30");
    await page.getByRole("button", { name: "Switch repository", exact: true }).click();
    await expect(page.locator("textarea[aria-label='Terminal input']:visible")).toHaveCount(1);
    await page.getByRole("button", { name: "Switch repository", exact: true }).click();
    await expect(page.locator("textarea[aria-label='Terminal input']:visible")).toHaveCount(3);
    await page.getByRole("button", { name: "Keep 2 renderers", exact: true }).click();
    await page.getByRole("button", { name: "Switch workspace", exact: true }).click();
    await expect(page.getByText("Active: b/one", { exact: false })).toBeVisible();
    await page.getByRole("button", { name: "Switch workspace", exact: true }).click();
    await expect(page.locator("textarea[aria-label='Terminal input']:visible")).toHaveCount(3);
    await page.locator("textarea[aria-label='Terminal input']:visible").first().focus();
    await page.keyboard.type("after-workspace");
    await page.keyboard.press("Enter");
    await expect.poll(() => records().find(value => value.input === "after-workspace")?.pid).toBe(pid);
    await app.close();
    const owner = createHash("sha256").update(`${root}/a/one`).digest("hex");
    const stateDir = path.join(root, "profile/terminal/layouts", owner);
    const { layout } = JSON.parse(readFileSync(path.join(stateDir, "state.json"), "utf8"));
    // An unreadable optional checkpoint must not discard this layout or its
    // live process identities when the upgraded app restores the profile.
    const checkpoint = path.join(stateDir, "scrollback", `${layout.tabs[0].id}.bin`);
    rmSync(checkpoint, { force: true });
    mkdirSync(checkpoint);
    // Remove the owned runtime's actual helper, not merely a JS wrapper.
    // Windows locks loaded DLLs; the new endpoint still proves owner separation there.
    if (process.platform !== "win32") rmSync(oldRuntime, { recursive: true, force: true });
    const entry = path.join(root, "upgraded-daemon.cjs");
    writeFileSync(entry, `require(${JSON.stringify(path.join(desktop, "dist-services/daemon/daemon-main.cjs"))});`);
    app = await launch(["--daemon-entry", entry]);
    page = await app.firstWindow();
    await expect(page.locator("textarea[aria-label='Terminal input']:visible")).toHaveCount(3);
    await expect(page.getByRole("separator").first()).toHaveAttribute("aria-valuenow", "30");
    await page.locator("textarea[aria-label='Terminal input']:visible").first().focus();
    await page.keyboard.type("after-application-upgrade");
    await page.keyboard.press("Enter");
    await expect.poll(() => records().find(value => value.input === "after-application-upgrade")?.pid).toBe(pid);
    const daemonTabs = page.locator('[data-session-type="daemon"]:visible');
    await expect(daemonTabs).toHaveCount(3);
    const existing = await daemonTabs.evaluateAll(tabs => tabs.map(tab => tab.getAttribute("data-tab-id")));
    await page.getByRole("button", { name: "New terminal", exact: true }).click();
    const newProof = path.join(root, "new-daemon.jsonl");
    await expect(daemonTabs).toHaveCount(4);
    // Focus on an older split can persist until the new pane mounts.
    const tabIds = await daemonTabs.evaluateAll(tabs => tabs.map(tab => tab.getAttribute("data-tab-id")));
    const created = tabIds.find(id => id && !existing.includes(id));
    expect(created).toBeTruthy();
    const input = page.locator("textarea[aria-label='Terminal input']:focus");
    await expect.poll(() => input.evaluate(element => element.closest("[data-terminal]")?.getAttribute("data-terminal"))).toBe(created);
    await page.keyboard.type([process.execPath, path.join(desktop, "tests/fixtures/terminal-recovery/agent.cjs"), newProof].map(quote).join(" "));
    await page.keyboard.press("Enter");
    await expect.poll(() => existsSync(newProof) && readFileSync(newProof, "utf8").includes('"input":"ready"')).toBe(true);
    await page.screenshot({ path: test.info().outputPath("terminal-recovery.png") });
    await expectRenderedFont(page);
  } finally {
    await app.close();
    const runtimes = path.join(root, "daemon/runtimes");
    const directories = [path.join(root, "daemon"), ...(existsSync(runtimes) ? readdirSync(runtimes).map(name => path.join(runtimes, name)) : [])];
    for (const directory of directories) {
      const pidFile = path.join(directory, "daemon-v2.pid");
      if (!existsSync(pidFile)) continue;
      const { pid } = JSON.parse(readFileSync(pidFile, "utf8"));
      try { process.kill(pid, "SIGTERM"); } catch {}
      await expect.poll(() => {
        try { process.kill(pid, 0); return false; }
        catch (error) { return (error as NodeJS.ErrnoException).code === "ESRCH"; }
      }, { timeout: 10_000 }).toBe(true);
    }
    rmSync(root, { recursive: true, force: true, maxRetries: 5 });
  }
});
