import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import test from "node:test";
import { expect, webkit } from "@playwright/test";

test("packaged WebKit renderer uses local Git, media and the terminal", { timeout: 90_000 }, async t => {
  const platform = { darwin: "mac", win32: "win", linux: "linux" }[process.platform];
  const extension = platform === "win" ? ".exe" : "";
  const output = path.resolve("release/native-shell", platform + "-" + process.arch);
  const resources = path.join(output, platform === "mac" ? "Crab.app/Contents/Resources" : "resources");
  const executable = path.join(output, platform === "mac" ? "Crab.app/Contents/MacOS/Crab" : "Crab" + extension);
  const root = mkdtempSync(path.join(tmpdir(), "crab-shell-"));
  let browser;
  let service;
  let exit;
  t.after(async () => {
    try {
      await browser?.close();
      if (!service) return;
      service.stdin.end();
      const kill = setTimeout(() => service.kill("SIGKILL"), 15_000);
      try { assert.equal((await exit)[0], 0); } finally { clearTimeout(kill); }
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
  const repo = path.join(root, "repo");
  const profile = path.join(root, "profile");
  mkdirSync(repo);
  mkdirSync(profile);
  const env = {
    ...process.env, HOME: root, USERPROFILE: root, CRAB_CACHE_DIR: path.join(root, "cache"),
    GIT_CONFIG_GLOBAL: path.join(root, "gitconfig"), GIT_CONFIG_NOSYSTEM: "1", CRAB_PTY_MODE: "in-process",
  };
  const git = (...args) => execFileSync(path.join(resources, "agent/git/bin/git" + extension), args,
    { env, cwd: repo, encoding: "utf8" }).trim();
  git("init", "-q", "-b", "main");
  writeFileSync(path.join(repo, "example.txt"), "Hello Crab");
  writeFileSync(path.join(repo, "audio.wav"), "RIFF1234WAVE");
  git("add", ".");
  git("-c", "user.name=Crab", "-c", "user.email=crab@example.invalid", "commit", "-qm", "Initial");

  service = spawn(path.join(resources, "node" + extension), [
    path.join(resources, "dist-services/main.cjs"), executable, profile,
  ], { cwd: resources, env, stdio: ["pipe", "pipe", "inherit"] });
  exit = once(service, "exit");
  let url = "";
  for await (const chunk of service.stdout) {
    url += chunk;
    if (url.includes("\n")) break;
  }
  assert.ok(url.startsWith("http://127.0.0.1:"));
  browser = await webkit.launch();
  const page = await browser.newPage();
  page.on("pageerror", error => console.error(error.message));
  await page.addInitScript(() => {
    window.nsh = { postMessage(message) {
      if (message.startsWith("titlebar:")) window.dragEdges = message.slice(9).split(",").map(Number);
    } };
  });
  await page.goto(url.trim());
  await page.getByRole("button", { name: "Skip", exact: true }).click();
  await page.getByRole("button", { name: "No thanks", exact: true }).click();
  await page.getByRole("button", { name: "Open Repository", exact: true }).first().waitFor();
  const result = await page.evaluate(async path => {
    const repo_id = "smoke";
    const handle = await window.crab.rpc("open_local", { repo_id, path });
    window.dispatchEvent(new CustomEvent("crab:repo-opened", { detail: { handle, path } }));
    const media = await window.crab.rpc("media_open", { repo_id, path: "audio.wav", native_session_id: handle.native_session_id });
    const response = await fetch(media.url, { headers: { Range: "bytes=0-3" } });
    const bytes = await response.text();
    await window.crab.rpc("media_close", { repo_id, media_id: media.media_id });
    return [response.status, bytes, (await fetch(media.url)).status];
  }, repo);
  assert.deepEqual(result, [206, "RIFF", 410]);
  await page.locator('[role="treeitem"][data-item-path="example.txt"]').first().click();
  await expect(page.getByText("Hello Crab", { exact: false }).first()).toBeVisible();
  // Exercise left and right window controls, then full screen with no insets.
  for (const [width, left, right] of [[1024, 84, 0], [540, 0, 144], [1280, 0, 0]]) {
    await page.setViewportSize({ width, height: 820 });
    await page.evaluate(([left, right]) => {
      document.documentElement.style.setProperty("--caption-left", left + "px");
      document.documentElement.style.setProperty("--caption-right", right + "px");
    }, [left, right]);
    await expect.poll(() => page.evaluate(([left, right]) => {
      const rect = label => document.querySelector(`header [aria-label="${label}"]`).getBoundingClientRect();
      const repo = rect("Repository overview");
      const [a, b, c, d] = window.dragEdges;
      return rect("Go back").left >= left && rect("Go forward").right <= a && a < b &&
        Math.round(repo.left) === b && Math.round(repo.right) === c && c < d &&
        d <= rect("Activity").left && rect("Terminal options").right <= innerWidth - right;
    }, [left, right])).toBe(true);
  }
  await page.getByRole("banner").getByRole("button", { name: "Terminal", exact: true }).click();
  const terminalPage = page.getByLabel("Terminal page", { exact: true });
  await expect(terminalPage).toBeVisible();
  const screen = terminalPage.locator("canvas").first();
  await expect(screen).toBeVisible({ timeout: 15000 });
  await screen.click();
  await page.keyboard.type("echo ghostty > ghostty-proof.txt");
  await page.keyboard.press("Enter");
  await expect.poll(() => git("ls-files", "--others", "--", "ghostty-proof.txt")).toBe("ghostty-proof.txt");
  const agents = await page.evaluate(async () => (await window.crab.termAgentList()).map(agent => agent.binary));
  assert.ok(agents.includes("claude") && agents.includes("codex"));
  const id = await page.evaluate(async cwd => {
    const terminal = await window.crab.termSpawn({ cwd, sessionType: "in-process" });
    await window.crab.termWrite(terminal.id, "echo working > shell-proof.txt\r");
    return terminal.id;
  }, repo);
  await expect.poll(() => git("ls-files", "--others", "--", "shell-proof.txt")).toBe("shell-proof.txt");
  await page.evaluate(id => window.crab.termKill(id), id);
  assert.match(readFileSync(path.join(repo, "shell-proof.txt"), "utf8"), /working/);
  await page.evaluate(() => window.crab.rpc("git_add_paths", { repo_id: "smoke", paths: ["shell-proof.txt"] }));
  assert.equal(git("diff", "--cached", "--name-only"), "shell-proof.txt");
});
