import { expect, test } from "@playwright/test";
import { execFileSync } from "node:child_process";
import { once } from "node:events";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import path from "node:path";
import { desktopApp } from "./native-app";
import { call, packagedExecutable } from "./packaged-app";

test("terminal opens a pull request and Ask agent passes only its review metadata", async () => {
  test.skip(process.platform === "win32", "The fixture CLI uses a POSIX script");
  test.setTimeout(90000);
  const root = mkdtempSync(path.join(tmpdir(), "crab-terminal-pr-"));
  const repo = path.join(root, "repo");
  mkdirSync(repo);
  const git = (...args: string[]) => execFileSync("git", args, { cwd: repo, encoding: "utf8" }).trim();
  git("init", "-q", "--initial-branch=main");
  git("-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false", "commit", "-qm", "base", "--allow-empty");
  const head = git("rev-parse", "HEAD");
  const pr = { number: 7, title: "Review pointer rules", state: "closed", body: "private description", labels: [],
    html_url: "https://example.invalid/pull/7", created_at: "2026-01-01T00:00:00Z", updated_at: "2026-01-01T00:00:00Z",
    head: { ref: "topic", sha: head }, base: { ref: "main", sha: head }, user: { login: "reviewer" } };
  const methods = new Set<string>();
  const forge = createServer((request, response) => {
    methods.add(request.method ?? "");
    const route = request.url?.split("?")[0] ?? "";
    const data = route.endsWith("/pulls/7") ? pr : route.endsWith("/pulls") ? [pr]
      : route.endsWith("/files") ? [{ filename: "model.bin", status: "modified", additions: 1, deletions: 1, patch: "private patch" }]
      : route.endsWith("/check-runs") ? { check_runs: [] } : [];
    response.writeHead(200, { "content-type": "application/json" });
    response.end(JSON.stringify(data));
  });
  forge.listen(0, "127.0.0.1");
  await once(forge, "listening");
  try {
    const address = forge.address();
    if (!address || typeof address === "string") throw new Error("Local forge unavailable");
    const origin = "http://127.0.0.1:" + address.port;
    git("remote", "add", "origin", origin + "/team/repo.git");
    const desktop = path.join(repo, ".crab", "desktop");
    mkdirSync(desktop, { recursive: true });
    writeFileSync(path.join(desktop, "settings.json"), JSON.stringify({
      forge_provider: "github", forge_base_url: origin, forge_token: "local-fixture",
    }));
    const binaryPath = path.join(root, "reviewer");
    writeFileSync(binaryPath, "#!/bin/sh\ncrab terminal context --pr > ../review-context\n", { mode: 0o755 });
    const settings = path.join(root, "settings.json");
    writeFileSync(settings, JSON.stringify({ orchestratorAgentConfigs: { codex: { binaryPath } } }));
    const app = await desktopApp.launch({ executablePath: packagedExecutable(), args: ["--user-data-dir=" + path.join(root, "profile")],
      env: { ...process.env, HOME: root, USERPROFILE: root, CRAB_DESKTOP_SETTINGS_PATH: settings,
        CRAB_PTY_MODE: "in-process", CRAB_CACHE_DIR: path.join(root, "cache") } });
    try {
      const page = await app.firstWindow();
      const button = (name: string) => page.getByRole("button", { name, exact: true });
      await button("Skip").click();
      await button("No thanks").click();
      const handle = await call(page, "open_local", { repo_id: "forge", path: repo });
      await page.evaluate(detail => window.dispatchEvent(new CustomEvent("crab:repo-opened", { detail })), { handle, path: repo });
      await page.getByRole("navigation", { name: "Primary" }).getByRole("button", { name: "Terminal", exact: true }).click();
      await page.locator("textarea[aria-label='Terminal input']:visible").first().focus();
      await page.keyboard.type("crab terminal show pr 7 > ../show 2>&1");
      await page.keyboard.press("Enter");
      const result = (name: string) => existsSync(path.join(root, name)) && readFileSync(path.join(root, name), "utf8");
      await expect.poll(() => result("show"), { timeout: 15000 }).toContain("requested");
      await expect(page.getByRole("heading", { name: /Review pointer rules/ })).toBeVisible();
      await button("Ask agent").click();
      await page.getByRole("menuitem", { name: /Codex/ }).click();
      await expect.poll(() => result("review-context"), { timeout: 15000 }).toContain("model.bin");
      const context = readFileSync(path.join(root, "review-context"), "utf8");
      expect(JSON.parse(context)).toMatchObject({ number: 7, status: "closed", head_sha: head, paths: ["model.bin"] });
      expect(context).not.toContain("private");
      expect([...methods]).toEqual(["GET"]);
    } finally { await app.close(); }
  } finally {
    forge.close();
    rmSync(root, { recursive: true, force: true });
  }
});
