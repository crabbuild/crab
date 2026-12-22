import { test, expect } from "@playwright/test";
import { execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import path from "node:path";
import { providers, providerIds } from "../../services/terminal-providers";
import { desktopApp } from "./native-app";
import { call, closeFixtureDaemon, packagedExecutable } from "./packaged-app";

// Explicit opt-in. Two billed prompts per provider, in disposable local worktrees.
for (const agent of providerIds) {
  test("live ACP chat and follow-up with " + agent, async () => {
    test.skip(!process.env.CRAB_LIVE_ACP?.split(",").includes(agent));
    test.setTimeout(240000);
    const binary = { codex: "codex-acp", claude: "claude-agent-acp", antigravity: "agy", opencode: "opencode", pi: "pi-acp" }[agent];
    const acpPath = execFileSync("which", [binary], { encoding: "utf8" }).trim();
    const acpArgs = agent === "antigravity" ? ["acp", "--process-per-session"] : agent === "opencode" ? ["acp"] : [];
    const root = mkdtempSync(path.join(tmpdir(), "crab-acp-chat-"));
    const repo = path.join(root, "project");
    const profile = path.join(root, "profile");
    const settings = path.join(root, "settings.json");
    const home = path.join(root, "home");
    const nonce = randomUUID().slice(0, 8);
    mkdirSync(home);
    mkdirSync(repo);
    const git = (...args: string[]) => execFileSync("git", args, { cwd: repo });
    git("init", "--initial-branch=main");
    writeFileSync(path.join(repo, "note.txt"), "Example");
    git("add", ".");
    git("-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false", "commit", "-m", "Initial");
    const provider = providers[agent];
    const config = { env: { HOME: homedir(), PATH: process.env.PATH, PI_CODING_AGENT_DIR: process.env.PI_CODING_AGENT_DIR }, acpPath, acpArgs };
    writeFileSync(settings, JSON.stringify({ orchestratorAgentConfigs: { [provider.type]: config } }));
    const env = Object.fromEntries(Object.entries(process.env).filter(([k]) => !k.startsWith("CODEX_") || k === "CODEX_HOME"));
    const app = await desktopApp.launch({ executablePath: packagedExecutable(), args: ["--user-data-dir=" + profile],
      env: { ...env, HOME: home, USERPROFILE: home, CRAB_DESKTOP_SETTINGS_PATH: settings, CRAB_PTY_MODE: "in-process", CRAB_CACHE_DIR: path.join(root, "cache") } });
    const page = await app.firstWindow();
    page.setDefaultTimeout(15000);
    const button = (name: string) => page.getByRole("button", { name, exact: true });
    try {
      await button("Skip").click();
      await button("No thanks").click();
      const handle = await call(page, "open_local", { repo_id: "live", path: repo });
      await page.evaluate(detail => window.dispatchEvent(new CustomEvent("crab:repo-opened", { detail })), { handle, path: repo });
      await page.locator('[role="treeitem"][data-item-path="note.txt"]').click({ button: "right" });
      await button("Ask Agent").click();
      await button("Agent provider").click();
      await page.getByRole("menuitemradio", { name: provider.name, exact: true }).click();
      const composer = page.locator("[data-agent-composer]");
      // Keep this recall test independent of filesystem tool permissions.
      await composer.getByRole("button", { name: /^Remove .*note.txt/ }).click();
      await button("Run options").click();
      await composer.getByRole("checkbox", { name: /Skip confirmation/ }).check();
      await composer.getByLabel("Agent task").fill("Use no tools. Remember this code and reply only with it. " + nonce);
      await button("Launch").click();
      const chat = page.getByRole("region", { name: "Agent conversation" });
      const completed = () => expect(chat.getByRole("button", { name: "Model", exact: true })).toBeVisible({ timeout: 90000 });
      await completed();
      await expect(chat.locator(".prose-review").filter({ hasText: nonce }).last()).toBeVisible();
      const reply = chat.getByLabel("Agent reply");
      await reply.fill("Use no tools. What was the eight character code I asked you to remember? Reply with that code alone.");
      await reply.press("Enter");
      await expect(chat.locator("article")).toHaveCount(2);
      await completed();
      await expect(chat.locator("article").last()).toContainText(nonce);
      await chat.getByRole("button", { name: "Session details" }).last().click();
      await expect(page.getByRole("dialog", { name: "Session details" })).toContainText("Reused connection");
      expect(git("status", "--porcelain").length).toBe(0);
    } finally {
      if (!page.isClosed()) await page.screenshot({ path: test.info().outputPath(agent + ".png") });
      await app.close();
      await closeFixtureDaemon(profile);
      rmSync(root, { recursive: true, force: true });
    }
  });
}
