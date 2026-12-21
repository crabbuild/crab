import { acpFixture } from "./acp-fixture";
import { expect, test } from "@playwright/test";
import { execFileSync } from "node:child_process";
import { once } from "node:events";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import path from "node:path";
import { desktopApp } from "./native-app";
import { call, packagedExecutable } from "./packaged-app";

test("terminal opens a pull request and Ask agent passes only its review metadata", async () => exercisePR(false));

test("agent drafts a reply without posting and shares only unresolved threads", async () => exercisePR(true));

async function exercisePR(compose: boolean) {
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
  const comment = { id: 12, node_id: "review-12", user: pr.user, created_at: pr.created_at, path: "model.bin", line: 1, body: "Explain the pointer" };
  const queries: string[] = [];
  const forge = createServer(async (request, response) => {
    methods.add(request.method ?? "");
    const route = request.url?.split("?")[0] ?? "";
    if (compose && route === "/graphql" && request.method === "POST") {
      let body = "";
      for await (const chunk of request) body += chunk;
      queries.push(JSON.parse(body).query);
      const nodes = [false, true].map(isResolved => ({ isResolved, isOutdated: isResolved, path: comment.path, line: 1,
        comments: { pageInfo: { hasNextPage: false }, nodes: [{ id: isResolved ? "review-12" : "review-13", body: isResolved ? "already resolved" : "still open" }] } }));
      response.writeHead(200, { "content-type": "application/json" });
      response.end(JSON.stringify({ data: { repository: { pullRequest: { headRefOid: head,
        reviewThreads: { pageInfo: { hasNextPage: false }, nodes } } } } }));
      return;
    }
    const data = compose && route.endsWith("/comments") ? [comment] : route.endsWith("/pulls/7") ? pr : route.endsWith("/pulls") ? [pr]
      : route.endsWith("/files") ? [{ filename: "model.bin", status: "modified", additions: 1, deletions: 1, patch: compose ? "@@ -1 +1 @@\n-old\n+new\n" : "private patch" }]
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
    writeFileSync(binaryPath, `#!/bin/sh
if [ "$1" = exec ]; then
  ${compose ? 'crab agent send parent "Checking files"' : ""}
  git rev-parse HEAD > ../isolated-head
  pwd > ../isolated-path
  if [ -f selected.txt ]; then cat selected.txt > ../copied; fi
  echo '{"type":"item.completed","item":{"type":"agent_message","text":"checked"}}'
  echo '{"type":"turn.completed"}'
else
  crab agent context --pr > ../review-context
fi
`, { mode: 0o755 });
    writeFileSync(path.join(root, ".zshrc"), "unset HISTFILE\n");
    const settings = path.join(root, "settings.json");
    const acpPath = acpFixture(root, "review", `
      execFileSync(${JSON.stringify(binaryPath)}, ["exec"]);
      text("checked");
    `);
    writeFileSync(settings, JSON.stringify({ orchestratorAgentConfigs: { codex: { binaryPath, acpPath } } }));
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
      await page.keyboard.type("crab agent show pr 7 > ../show 2>&1");
      await page.keyboard.press("Enter");
      const result = (name: string) => existsSync(path.join(root, name)) && readFileSync(path.join(root, name), "utf8");
      await expect.poll(() => result("show"), { timeout: 15000 }).toContain("requested");
      await expect(page.getByRole("heading", { name: /Review pointer rules/ })).toBeVisible();
      if (compose) {
        const composer = page.locator("[data-agent-composer]");
        await button("Address unresolved comments").click();
        await expect(composer).toContainText("1 unresolved");
        await button("PR #7 · 1 unresolved").click();
        await expect(composer).toContainText("still open");
        await expect(composer).not.toContainText("already resolved");
        await button("Remove PR #7 · 1 unresolved").click();
        await composer.getByLabel("Agent task").fill("");
        await button("Hide agent composer").click();
        await button("Draft reply").first().click();
        await button("Context").click();
        await button("Collections").click();
        await composer.getByLabel("Collection name").fill("discussion");
        await button("Save context").click();
        await button("New task").click();
        await button("Context").click();
        await button("Collections").click();
        await button("discussion · 1").click();
        await expect(composer.getByLabel("Agent session")).toBeEnabled();
        await expect(composer.getByLabel("Agent task")).toHaveValue("");
        await button("New task").click();
        await button("Hide agent composer").click();
        await button("Draft reply").first().click();
        await button("Agent provider").click();
        await page.getByRole("menuitemradio", { name: "Codex", exact: true }).click();
        await button("Review launch").click();
        await expect(page.getByRole("alertdialog")).toContainText(comment.body);
        await button("Confirm").click();
        await expect.poll(() => result("isolated-head"), { timeout: 15000 }).toContain(head);
        await button("Insert agent draft").first().click({ timeout: 15000 });
        await expect(page.getByPlaceholder("Leave a comment…")).toHaveValue("checked");
        await page.getByRole("button", { name: /Files changed/ }).click();
        await button("Ask about comment").first().click();
        await button("PR #7 · model.bin:1").click();
        await expect(composer.locator("pre")).toContainText(/resolved.*true.*outdated.*true/s);
        expect(queries).toHaveLength(2);
        expect(queries[0]).toMatch(/^query.*reviewThreads/s);
        expect([...methods]).toEqual(["GET", "POST"]);
        return;
      }
      await button("Ask about PR").click();
      await page.locator("[data-agent-composer]").getByRole("button", { name: "Run options" }).click();
      await button("Agent terminal presets").click();
      await page.getByRole("menuitem", { name: /Codex/ }).click();
      await expect.poll(() => result("review-context"), { timeout: 15000 }).toContain("model.bin");
      const context = readFileSync(path.join(root, "review-context"), "utf8");
      expect(JSON.parse(context)).toMatchObject({ number: 7, status: "closed", head_sha: head, paths: ["model.bin"] });
      expect(context).not.toContain("private");
      await page.locator("textarea[aria-label='Terminal input']:visible").first().focus();
      await page.keyboard.type("crab agent show pr 7");
      await page.keyboard.press("Enter");
      await button("Ask about PR").click();
      await page.locator("[data-agent-composer]").getByRole("button", { name: "Run options" }).click();
      await button("Agent terminal presets").click();
      await page.getByRole("menuitem", { name: "Work in isolated worktree" }).hover();
      await page.getByRole("menuitem", { name: /Start .*Codex/ }).click();
      await button("OK").click();
      await expect(page.getByRole("alertdialog")).toContainText(head);
      await button("Confirm").click();
      await expect.poll(() => result("isolated-head"), { timeout: 15000 }).toContain(head);
      expect(result("isolated-path")).toContain("repo-crab-pr-");
      const file = path.join(repo, "selected.txt");
      writeFileSync(file, "staged version\n");
      git("add", "selected.txt");
      writeFileSync(file, "working version\n");
      await page.locator("textarea[aria-label='Terminal input']:visible").first().focus();
      await page.keyboard.type("crab agent show changes");
      await page.keyboard.press("Enter");
      await button("Ask about staged changes").click({ timeout: 10000 });
      await page.locator("[data-agent-composer]").getByRole("button", { name: "Run options" }).click();
      await button("Agent terminal presets").click();
      await page.getByRole("menuitem", { name: "Work in isolated worktree" }).hover();
      await page.getByRole("menuitem", { name: /Start .*Codex/ }).click();
      await button("OK").click({ timeout: 10000 });
      const preview = page.getByRole("alertdialog");
      await expect(preview).toContainText("+staged version");
      await expect(preview).not.toContainText("working version");
      await button("Confirm").click();
      await expect.poll(() => result("copied"), { timeout: 15000 }).toBe("staged version\n");
      expect(readFileSync(file, "utf8")).toBe("working version\n");
      const unread = button("Agent runs 2 unread");
      await expect(unread).toBeVisible();
      await unread.click();
      const group = page.getByRole("region", { name: /^Tasks from / });
      await expect(group.getByRole("button", { name: /^Switch to task / })).toHaveCount(2);
      await page.getByRole("dialog", { name: "Agent runs" }).screenshot({ path: test.info().outputPath("agent-runs.png") });
      await group.getByRole("button", { name: /^Switch to task staged-/ }).click();
      const task = page.getByRole("navigation", { name: "Agent task" });
      const visit = task.getByRole("button", { name: /^Open worktree for staged-/ });
      const cwd = readFileSync(path.join(root, "isolated-path"), "utf8").trim();
      const branch = execFileSync("git", ["branch", "--show-current"], { cwd, encoding: "utf8" }).trim();
      await expect(visit).toHaveText(branch);
      await visit.click();
      const back = page.getByRole("button", { name: /^Back to staged-/ });
      await expect(back).toBeVisible();
      await expect(page).toHaveTitle("Crab Desktop — repo / " + path.basename(cwd));
      await page.locator("textarea[aria-label='Terminal input']:visible").first().focus();
      await page.keyboard.type("git rev-parse --show-toplevel > ../visited");
      await page.keyboard.press("Enter");
      await expect.poll(() => result("visited")).toBe(cwd + "\n");
      await back.click();
      await expect(visit).toBeVisible();
      await expect(unread).toBeVisible();
      await unread.click();
      await group.getByRole("button", { name: /^Open worktree for staged-/ }).click();
      await expect(back).toBeVisible();
      await back.click();
      await expect(visit).toBeVisible();
      execFileSync("git", ["branch", "-m", "renamed"], { cwd });
      await visit.click();
      await expect(page.getByText("Cannot open worktree", { exact: true })).toBeVisible();
      await button("Back to parent terminal").click();
      await expect(task).toBeHidden();
      const helper = page.locator("[data-tab-id]").filter({ hasText: "staged-" });
      await helper.hover();
      await helper.getByRole("button", { name: "Close terminal" }).click();
      await expect(helper).toHaveCount(0);
      await unread.click();
      const report = page.locator("details").filter({ hasText: "Report · staged-" });
      await report.locator("summary").click();
      await expect(report).toContainText("checked");
      await report.getByRole("button", { name: "Mark read" }).click();
      await expect(report).toHaveCount(0);
      await page.keyboard.press("Escape");
      await expect(button("Agent runs 1 unread")).toBeVisible();

      const second = path.join(root, "other");
      git("clone", "--quiet", "--local", repo, second);
      const other = await call(page, "open_local", { repo_id: "other", path: second });
      await page.evaluate(detail => window.dispatchEvent(new CustomEvent("crab:repo-opened", { detail })), { handle: other, path: second });
      await expect(button("Agent runs 1 unread")).toBeHidden();
      await button("Terminal options").click();
      await page.getByRole("menuitem", { name: /repo · Unread report · pr-/ }).click({ timeout: 8000 });
      await button("Agent runs 1 unread").click({ timeout: 8000 });
      await expect(page.locator("summary").filter({ hasText: "Report · pr-" })).toBeVisible();
      expect([...methods]).toEqual(["GET"]);
    } finally { await app.close(); }
  } finally {
    forge.close();
    rmSync(root, { recursive: true, force: true });
  }
}
