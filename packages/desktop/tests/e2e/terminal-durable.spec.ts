import { test, expect } from "@playwright/test";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { randomUUID } from "node:crypto";
import { homedir, tmpdir } from "node:os";
import path from "node:path";
import { desktopApp } from "./native-app";
import { call, closeFixtureDaemon, packagedExecutable } from "./packaged-app";

for (const live of [false, true]) test(`durable terminal reports and exact conversation resume with ${live ? "installed Codex and Claude" : "fixture CLIs"}`, async () => {
  test.skip(process.platform === "win32" || (live && process.env.CRAB_LIVE_AGENTS !== "1"), "Requires POSIX and opt-in for provider use");
  test.setTimeout(live ? 480_000 : 100_000);
  const root = mkdtempSync(path.join(tmpdir(), "crab-run-"));
  const repo = path.join(root, "repo");
  const home = path.join(root, "home");
  const profile = path.join(root, "profile");
  const settings = path.join(root, "settings.json");
  const model = process.env.CRAB_TEST_CODEX_MODEL;
  if (model && !/^[\w.-]+$/.test(model)) throw new Error("Invalid test model");
  mkdirSync(repo);
  mkdirSync(home);
  const git = (...args: string[]) => execFileSync("git", args, { cwd: repo, encoding: "utf8" }).trim();
  git("init", "--initial-branch=main");
  git("config", "user.email", "test@example.invalid");
  git("config", "user.name", "Test");
  git("config", "commit.gpgsign", "false");
  writeFileSync(path.join(repo, "marker.txt"), "parent");
  const build = { cmd: { argv: ["node", "-e", "require('fs').writeFileSync('result', 'built')"] }, outs: ["result"] };
  writeFileSync(path.join(repo, "test.workflow.yaml"), JSON.stringify({ stages: { build } }));
  git("add", ".");
  git("commit", "-m", "Initial");
  const clients = ["codex", "claude"];
  const words = clients.map(() => randomUUID().slice(0, 8));
  const config = (agent: string, index: number) => {
    if (live) return { binaryPath: execFileSync("which", [agent], { encoding: "utf8" }).trim(), env: { HOME: homedir() } };
    const binaryPath = path.join(root, agent);
    const session = randomUUID();
    const start = index ? { type: "system", subtype: "init", session_id: session } : { type: "thread.started", thread_id: session };
    const report = (text: string) => JSON.stringify(index ? { type: "result", result: text } :
      { type: "item.completed", item: { type: "agent_message", text } }) + (index ? "" : '\n{"type":"turn.completed"}');
    writeFileSync(binaryPath, `#!/bin/sh
set -eu
echo '${JSON.stringify(start)}'
case "$*" in
  *"resume ${session}"*) echo '${report("recalled-" + words[index])}'; exit 0 ;;
  *"resume "*) exit 3 ;;
esac
echo "$$" > "../${agent}.pid"
while ! test -f ../release; do sleep 0.1; done
echo content > "${agent}.txt"
git add "${agent}.txt"
git commit -qm "${agent} change"
echo '${report("ready-" + words[index])}'
`, { mode: 0o755 });
    return { binaryPath };
  };
  writeFileSync(settings, JSON.stringify({ orchestratorAgentConfigs: { codex: config("codex", 0), "claude-code": config("claude", 1) } }));
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !key.startsWith("CODEX_") || key === "CODEX_HOME"));
  // Change the daemon entry path across launches, as when replacing a bundle.
  const entry = path.join(root, "previous-daemon.cjs");
  const resources = path.resolve(path.dirname(packagedExecutable()), process.platform === "darwin" ? "../Resources" : "resources");
  writeFileSync(entry, "require(" + JSON.stringify(path.join(resources, "dist-services/daemon/daemon-main.cjs")) + ");");
  const launch = () => desktopApp.launch({
    executablePath: packagedExecutable(), args: ["--user-data-dir=" + profile],
    env: { ...env, CRAB_DAEMON_ENTRY: existsSync(entry) ? entry : "", HOME: home, USERPROFILE: home, CRAB_DESKTOP_SETTINGS_PATH: settings, CRAB_PTY_MODE: "auto", CRAB_CACHE_DIR: path.join(root, "cache") },
  });
  let app = await launch();
  let page = await app.firstWindow();
  const input = () => page.locator("textarea[aria-label='Terminal input']:visible").first();
  let seq = 0;
  async function command(args: string, approve = false) {
    const dest = "../out-" + ++seq;
    await input().focus();
    await page.keyboard.type("crab terminal " + args + " > " + dest + " 2>../err || cp ../err " + dest);
    await page.keyboard.press("Enter");
    const file = path.join(repo, dest);
    if (approve) {
      const confirm = page.getByRole("alertdialog").getByRole("button", { name: "Confirm" });
      await expect.poll(async () => existsSync(file) && readFileSync(file, "utf8").length > 0 || await confirm.isVisible(), { timeout: 15000 }).toBe(true);
      if (await confirm.isVisible()) await confirm.click();
    }
    await expect.poll(() => existsSync(file) && readFileSync(file, "utf8").trim().length > 0, { timeout: 40000 }).toBe(true);
    const text = readFileSync(file, "utf8");
    if (!/^[{[]/.test(text)) throw new Error(args.split(" ")[0] + " failed: " + text.slice(0, 160));
    return JSON.parse(text);
  }
  const finished = () => page.locator('[data-program-state="done"],[data-program-state="error"],[data-program-state="unreported"]');
  try {
    await page.getByRole("button", { name: "Skip", exact: true }).click();
    await page.getByRole("button", { name: "No thanks", exact: true }).click();
    await expect.poll(() => page.evaluate(async () => {
      try { return (await window.crab.getPtyMode()).resolvedMode; } catch { return ""; }
    })).toBe("daemon");
    const handle = await call(page, "open_local", { repo_id: "durable", path: repo });
    await page.evaluate(detail => window.dispatchEvent(new CustomEvent("crab:repo-opened", { detail })), { handle, path: repo });
    const terminal = () => page.getByRole("navigation", { name: "Primary" }).getByRole("button", { name: "Terminal", exact: true });
    await terminal().click();
    const jobs: Array<{ runId: string; cwd: string; durableId: string }> = [];
    for (const [i, agent] of clients.entries()) {
      const option = live && !i && model ? "--model " + model + " " : "";
      jobs.push(await command(`run --bg --name task${i} --durable ${option}${agent} 'Remember the word ${words[i]} for a later follow-up. Respond with exactly ready-${words[i]}. Do not edit anything or call tools.'`, true));
    }
    expect(jobs[0].cwd).not.toEqual(jobs[1].cwd);
    expect(jobs.every(job => job.durableId.startsWith("term-a-"))).toBe(true);
    if (!live) await expect.poll(() => clients.every(name => existsSync(path.join(root, name + ".pid")))).toBe(true);
    await app.close({ persist: true });
    rmSync(entry);
    if (!live) for (const name of clients) process.kill(Number(readFileSync(path.join(root, name + ".pid"), "utf8")), 0);
    app = await launch();
    page = await app.firstWindow();
    await expect(input()).toBeVisible({ timeout: 20000 });
    if (!live) writeFileSync(path.join(root, "release"), "");
    await expect(finished()).toHaveCount(2, { timeout: live ? 170000 : 15000 });
    if (!live) {
      await page.reload();
      await expect(input()).toBeVisible();
      await expect(finished()).toHaveCount(2);
    }
    const reports = await command("receive");
    const events = await command("events --once");
    const sessions: string[] = [];
    for (const [i, word] of words.entries()) {
      const status = await command("status task" + i);
      console.log(clients[i], "durable exit", status.exitCode, "report", status.reported, "session captured", !!status.session);
      expect(status).toMatchObject({ exitCode: 0, runId: jobs[i].runId, session: expect.any(String) });
      sessions.push(status.session);
      expect(reports.some((row: { text: string }) => row.text === "ready-" + word)).toBe(true);
      expect(events.events).toContainEqual(expect.objectContaining({ name: "task" + i, type: "report", text: "ready-" + word }));
      expect((await command("read task" + i + " --lines 2")).lines.join(" ")).toContain("ready-" + word);
    }
    if (live) {
      // Synthetic fixture commits exercise the same Git actions without granting
      // either installed CLI additional write permissions.
      for (const [i, job] of jobs.entries()) {
        const name = clients[i];
        writeFileSync(path.join(job.cwd, name + ".txt"), "content\n");
        git("-C", job.cwd, "add", name + ".txt");
        git("-C", job.cwd, "commit", "-m", name + " change");
        expect(await command("commits task" + i)).toEqual([]);
      }
      await page.reload();
      await expect(input()).toBeVisible();
    }
    for (const [i, job] of jobs.entries()) {
      const resumed = await command(`resume ${live ? job.runId : "task" + i} 'What was the word I asked you to remember? Return exactly recalled-WORD with WORD replaced. Do not use tools.'`, true);
      expect(resumed.cwd).toEqual(job.cwd);
      expect(resumed.session).toBe(sessions[i]);
    }
    await expect(finished()).toHaveCount(2, { timeout: live ? 170000 : 15000 });
    const answers = await command("receive");
    for (const [i, word] of words.entries()) {
      expect(answers.some((row: { text: string }) => row.text === "recalled-" + word)).toBe(true);
      console.log(clients[i], "recalled its own word");
    }
    const [commit] = await command("commits task0");
    expect(commit.subject).toBe("codex change");
    expect((await command("diff task0 codex.txt --committed")).patch).toContain("+content");
    writeFileSync(path.join(repo, "marker.txt"), "manual edit");
    await expect(command("merge task0")).rejects.toThrow("Commit or stash");
    writeFileSync(path.join(repo, "marker.txt"), "parent");
    expect((await command("merge task0", true)).head).toBe(commit.sha);
    expect(readFileSync(path.join(repo, "codex.txt"), "utf8")).toBe("content\n");
    const [other] = await command("commits task1");
    await command("cherry-pick task1 " + other.sha, true);
    expect(readFileSync(path.join(repo, "claude.txt"), "utf8")).toBe("content\n");
    await command("discard task1", true);
    expect(existsSync(jobs[1].cwd)).toBe(false);
    expect((await command("workflow validate test.workflow.yaml")).valid).toBe(true);
    expect(await command("workflow graph test.workflow.yaml")).toBeTruthy();
    expect((await command("workflow status test.workflow.yaml")).stages).toHaveLength(1);
    const before = await command("events --once");
    expect(before.cursor).toMatch(/^[a-f0-9-]{36}$/);
    await input().focus();
    await page.keyboard.type("crab terminal events --after " + before.cursor + " > ../watch & watcher=$!");
    await page.keyboard.press("Enter");
    await command("show workflow test.workflow.yaml");
    await expect(page.locator('.react-flow__node[data-id="build"]')).toBeVisible();
    await page.getByRole("button", { name: "Run All", exact: true }).click();
    await expect(page.getByRole("tabpanel", { name: "Editor", exact: true }).getByText("Completed", { exact: true })).toBeVisible({ timeout: 25000 });
    expect(readFileSync(path.join(repo, "result"), "utf8")).toBe("built");
    await terminal().click();
    const watcher = path.join(root, "watch");
    await expect.poll(() => existsSync(watcher) && readFileSync(watcher, "utf8").includes('"type":"workflow"')).toBe(true);
    await input().focus();
    await page.keyboard.type('kill "$watcher"');
    await page.keyboard.press("Enter");
    const progress = await command("events --once");
    expect(progress.events).toContainEqual(expect.objectContaining({ type: "workflow", path: "test.workflow.yaml", stage: "build", status: "done" }));
    await command("show commit " + commit.sha);
    await expect(page.getByText("codex change", { exact: true }).first()).toBeVisible();
    await terminal().click();
    await command("show file marker.txt");
    await expect(page.getByText("marker.txt", { exact: true }).first()).toBeVisible();
  } finally {
    await app.close();
    try { await closeFixtureDaemon(profile); }
    finally { rmSync(root, { recursive: true, force: true }); }
  }
});
