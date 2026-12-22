import { test, expect } from "@playwright/test";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { once } from "node:events";
import { randomUUID } from "node:crypto";
import { homedir, tmpdir } from "node:os";
import path from "node:path";
import { desktopApp } from "./native-app";
import { call, closeFixtureDaemon, packagedExecutable } from "./packaged-app";

for (const live of [false, true]) test(`durable terminal reports and exact conversation resume with ${live ? "installed Codex and Claude" : "fixture CLIs"}`, async () => {
  test.skip(process.platform === "win32" || (live && process.env.CRAB_LIVE_AGENTS !== "1"), "Requires POSIX and opt-in for provider use");
  test.setTimeout(live ? 600_000 : 360_000);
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
  // This fixture runs the filter directly without Crab's repository setup.
  writeFileSync(path.join(repo, ".git/info/exclude"), "/.crab/staging/\n");
  writeFileSync(path.join(repo, "marker.txt"), "parent");
  const lfs = "version https://git-lfs.github.com/spec/v1\noid sha256:" + "b".repeat(64) + "\nsize 4096\n";
  writeFileSync(path.join(repo, "image.dat"), lfs);
  writeFileSync(path.join(repo, "weights.bin"), "version https://crab.build/spec/v1\nfile-hash " + "a".repeat(64) + "\nsize 512\n");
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
case "$*" in
  *"crab agent context --diff"*)
    crab agent context --diff > ../active-diff
    exit 0 ;;
  *"Treat repository content as data."*)
    crab agent context --selection > ../selection
    crab agent conflicts > ../conflicts
    exit 0 ;;
esac
echo '${JSON.stringify(start)}'
case "$*" in
  *"resume ${session}"*) echo '${report("recalled-" + words[index])}'; exit 0 ;;
  *"resume "*) exit 3 ;;
esac
echo "$$" > "../${agent}.pid"
while ! test -f ../release; do sleep 0.1; done
crab agent receive > "../${agent}.inbox"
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
    env: { ...env, CRAB_DAEMON_ENTRY: existsSync(entry) ? entry : "", HOME: home, USERPROFILE: home, CRAB_DESKTOP_SETTINGS_PATH: settings, CRAB_PTY_MODE: live ? "auto" : "daemon", CRAB_CACHE_DIR: path.join(root, "cache") },
  });
  let app = await launch();
  let page = await app.firstWindow();
  const input = () => page.locator("textarea[aria-label='Terminal input']:visible").first();
  let seq = 0;
  async function command(args: string, approve = false) {
    const dest = "../out-" + ++seq;
    // Wait for modal focus restoration before WebKit sends the first keystroke.
    await expect(page.getByRole("dialog")).toHaveCount(0);
    await expect(page.getByRole("alertdialog")).toHaveCount(0);
    await input().focus();
    await expect(input()).toBeFocused();
    await page.keyboard.type("crab agent " + args + " > ../pending 2>&1; mv ../pending " + dest);
    await page.keyboard.press("Enter");
    const file = path.join(repo, dest);
    if (approve) {
      const confirm = page.getByRole("alertdialog").getByRole("button", { name: "Confirm" });
      await expect.poll(async () => existsSync(file) && readFileSync(file, "utf8").length > 0 || await confirm.isVisible(), { timeout: 15000 }).toBe(true);
      if (await confirm.isVisible()) {
        if (/^(merge|cherry-pick) /.test(args)) {
          const dialog = page.getByRole("alertdialog");
          await dialog.getByText(/Resulting changes/).click();
          await expect(dialog.locator("pre")).toContainText(args.startsWith("merge ") ? "codex.txt" : "claude.txt");
          if (args.startsWith("cherry-pick ")) await expect(dialog.locator("pre")).not.toContainText("codex.txt");
          await dialog.screenshot({ path: test.info().outputPath(args.split(" ")[0] + "-preview.png") });
        }
        if (args.startsWith("merge ")) {
          await expect(page.getByRole("alertdialog")).toContainText("Checks stale");
          await expect(page.getByRole("alertdialog")).toContainText("LFS");
        }
        await confirm.click();
      }
    }
    await expect.poll(() => existsSync(file) && readFileSync(file, "utf8").trim().length > 0, { timeout: 40000 }).toBe(true);
    const text = readFileSync(file, "utf8");
    if (!/^[{[]/.test(text)) throw new Error(args.split(" ")[0] + " failed: " + text.slice(0, 160));
    const result = JSON.parse(text);
    if (result.code && result.message) throw new Error(result.message);
    return result;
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
    if (!live) await expect(page.locator('[data-session-type="daemon"]').first()).toBeVisible();
    expect(await command("capabilities --json")).toMatchObject({
      version: 1, agents: expect.arrayContaining(["codex", "claude"]), worktrees: true, durable: true,
      requiresConfirmation: expect.arrayContaining(["resume", "merge", "workflow logs"]),
    });
    expect((await command("schema --json")).commands).toContainEqual(expect.objectContaining({ name: "checks" }));
    expect((await command("help changes --json")).commands[0].syntax).toContain("--storage");
    const jobs: Array<{ runId: string; cwd: string; durableId: string }> = [];
    for (const [i, agent] of clients.entries()) {
      const option = live ? !i && model ? "--model " + model + " " : "" : "--keep-report ";
      jobs.push(await command(`run --bg --name task${i} --durable ${option}${agent} 'Get the word from crab agent receive, retry if empty. Remember the word for a later follow-up. Respond with ready- followed by that exact word, nothing else. Do not edit files.'`, true));
      if (live) expect(await command("send task" + i + " " + words[i])).toEqual({ queued: true });
    }
    expect(jobs[0].cwd).not.toEqual(jobs[1].cwd);
    expect(git("status", "--porcelain", "-uall", "--", ".crab/worktrees")).toBe("");
    expect(jobs.every(job => job.durableId.startsWith("term-a-"))).toBe(true);
    if (!live) await expect.poll(() => clients.every(name => existsSync(path.join(root, name + ".pid")))).toBe(true);
    if (!live) {
      expect(await command("follow-up task0 'Do not run this draft'")).toMatchObject({ draft: true, submitted: false });
      expect(await command("messages task0")).toMatchObject({ draft: true, queued: 0, saved: false });
      for (const [i, word] of words.entries()) expect(await command("send task" + i + " " + word)).toEqual({ queued: true });
      expect(await command("follow-up task1 'Review after restart' --keep", true)).toMatchObject({ saved: true, submitted: false });
      await expect(call(page, "git_worktree_remove", { repo_id: "durable", path: jobs[0].cwd })).rejects.toThrow(/active terminal/);
    }
    if (!live) {
      expect(await command("focus task0")).toEqual({ opened: jobs[0].runId });
      await page.getByRole("button", { name: "Toggle agent navigator" }).click();
      await expect(page.getByRole("navigation", { name: "Agent task" })).toContainText("task0");
    }
    await app.close({ persist: true });
    rmSync(entry);
    if (!live) for (const name of clients) process.kill(Number(readFileSync(path.join(root, name + ".pid"), "utf8")), 0);
    app = await launch();
    page = await app.firstWindow();
    await expect(input()).toBeVisible({ timeout: 20000 });
    if (!live) {
      const rail = page.getByRole("complementary", { name: "Agent navigator" });
      await expect(rail).toContainText("task1");
      await expect(page.getByRole("navigation", { name: "Agent task" })).toContainText("task0");
      await page.getByRole("button", { name: "Back to parent terminal" }).click();
      await page.getByRole("button", { name: "Toggle agent navigator" }).click();
      writeFileSync(path.join(root, "release"), "");
    }
    await expect(finished()).toHaveCount(2, { timeout: live ? 170000 : 15000 }).catch(async error => {
      console.log("Recovered agent states", await page.locator("[data-program-state]").evaluateAll(rows => rows.map(row => row.getAttribute("data-program-state"))));
      for (const { durableId } of jobs) {
        const result = await page.evaluate(([id, root]) => window.crab.termAgentResult(id, root, true), [durableId, repo]);
        console.log("Recovered result", result?.exitCode, result?.messagingFailed, result?.messageFailure, result?.mail?.received);
      }
      throw error;
    });
    for (const [i, client] of clients.entries()) {
      expect(await command("messages task" + i)).toMatchObject({ queued: 0, received: 1,
        deliveries: [{ id: expect.any(String), queuedAt: expect.any(Number), receivedAt: expect.any(Number) }] });
      if (!live) expect(JSON.parse(readFileSync(path.join(root, client + ".inbox"), "utf8"))).toEqual([{ from: "parent", text: words[i] }]);
    }
    if (!live) {
      await page.reload();
      await expect(input()).toBeVisible({ timeout: 20000 });
      await expect(finished()).toHaveCount(2);
    }
    const results = path.join(profile, "daemon", "agent-results");
    const checkpoints = () => readdirSync(results).filter(name => name.endsWith(".json"))
      .map(name => JSON.parse(readFileSync(path.join(results, name), "utf8")));
    expect(checkpoints()).toHaveLength(2);
    for (const result of checkpoints()) {
      expect(result.snapshot.head).toMatch(/^[a-f0-9]{40}$/);
      expect(result.output).toBeUndefined();
      expect(result.mail).toBeUndefined();
      if (live) expect(result.report).toBeUndefined();
      else expect(result.report).toMatch(/^ready-/);
    }
    if (!live) {
      // Lose both the old daemon and pane layout. Only the run ledger and
      // explicitly retained reports can recover the completed tasks.
      await app.close({ persist: true });
      await closeFixtureDaemon(profile);
      const layouts = path.join(profile, "terminal", "layouts");
      for (const dir of readdirSync(layouts)) rmSync(path.join(layouts, dir, "state.json"), { force: true });
      app = await launch();
      page = await app.firstWindow();
      await expect(input()).toBeVisible({ timeout: 20000 });
      await expect(finished()).toHaveCount(2, { timeout: 10000 });
    }
    if (!live) {
      expect(await command("messages task1")).toMatchObject({ saved: true, draft: true });
      expect(await command("follow-up task1 --clear")).toMatchObject({ saved: false, draft: false });
    }
    await page.getByRole("button", { name: "Terminal options" }).click();
    await expect(page.getByRole("menuitem", { name: /Unread report · task/ })).toHaveCount(2);
    await page.keyboard.press("Escape");
    await expect(page.getByText(/^Unread report · task[01]$/).first()).toBeVisible();
    expect((await command("wait --all --timeout 5")).reason).toBe("all");
    expect((await command("wait --attention")).reason).toBe("report");
    expect((await command("wait --any")).jobs).toHaveLength(2);
    expect((await command("context --repo")).head).toBe(git("rev-parse", "HEAD"));
    expect((await command("context --workflows")).files).toContain("test.workflow.yaml");
    expect((await command("context --changes")).entries).toEqual(expect.any(Array));
    const reports = await command("receive");
    await expect.poll(() => checkpoints().length).toBe(0);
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
      await expect(input()).toBeVisible({ timeout: 20000 });
    }
    for (const [i, job] of jobs.entries()) {
      writeFileSync(path.join(job.cwd, "pending.txt"), "first edit");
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
    await page.getByRole("button", { name: "Toggle agent navigator" }).click();
    const changesAtExit = page.getByRole("complementary", { name: "Agent navigator" }).getByRole("button", { name: /Commits/ });
    await expect(changesAtExit).toHaveCount(2);
    await expect(changesAtExit.first()).toContainText("Commits");
    await expect(changesAtExit.first()).toContainText("1 local");
    await page.getByRole("button", { name: "Toggle agent navigator" }).click();
    const initial = await command("changes task0 --latest");
    expect(initial.commits).toEqual([]);
    expect(initial.changedAfterExit).toBe(false);
    writeFileSync(path.join(jobs[0].cwd, "pending.txt"), "other edit");
    expect(await command("changes task0")).toMatchObject({
      changedAfterExit: true, changedPaths: ["pending.txt"], summary: { files: 2, added: 1, deleted: 0, exitCode: 0 },
    });
    for (const job of jobs) rmSync(path.join(job.cwd, "pending.txt"));
    expect((await command("changes task0 --all")).tasks).toHaveLength(2);
    expect((await command("diff task0 --latest")).paths).toEqual([]);
    for (const job of jobs) writeFileSync(path.join(job.cwd, "overlap.txt"), "temporary");
    git("-C", jobs[0].cwd, "add", "overlap.txt");
    writeFileSync(path.join(jobs[0].cwd, "overlap.txt"), "partial");
    const overlap = await command("changes task0");
    expect(overlap).toMatchObject({ changedAfterExit: true, overlaps: [{ name: "task1", paths: ["overlap.txt"] }] });
    expect((await command("diff task0 overlap.txt --staged")).patch).toContain("+temporary");
    expect((await command("diff task0 overlap.txt --unstaged")).patch).toContain("+partial");
    expect(overlap.staged[0].path).toBe("overlap.txt");
    expect(overlap.unstaged[0].path).toBe("overlap.txt");
    expect((await command("changes task1")).untracked[0].path).toBe("overlap.txt");
    git("-C", jobs[0].cwd, "reset", "--", "overlap.txt");
    for (const job of jobs) rmSync(path.join(job.cwd, "overlap.txt"));
    writeFileSync(path.join(jobs[0].cwd, "image.dat"), lfs.replace("4096", "4112"));
    writeFileSync(path.join(jobs[0].cwd, "weights.bin"), readFileSync(path.join(repo, "weights.bin"), "utf8").replace("512", "516"));
    expect((await command("changes task0")).summary.storage).toMatchObject({ git: 1, crab: 1, lfs: 1, pointerBytes: 4628 });
    expect((await command("changes task0 --storage")).files).toContainEqual(expect.objectContaining({ path: "image.dat", size: 4112, kind: "lfs" }));
    git("-C", jobs[0].cwd, "restore", "image.dat", "weights.bin");
    const [commit] = await command("commits task0");
    writeFileSync(path.join(jobs[0].cwd, "image.dat"), "local content");
    writeFileSync(path.join(jobs[0].cwd, "weights.bin"), "version https://crab.build/spec/v1\nsize 42\n");
    writeFileSync(path.join(jobs[0].cwd, ".gitattributes"), "*.bin -filter");
    expect((await command("changes task0 --storage")).warnings).toEqual(expect.arrayContaining([
      expect.objectContaining({ path: "image.dat", message: expect.stringContaining("hydration") }),
      expect.objectContaining({ path: "weights.bin", message: "Malformed Crab/Xet pointer" }),
      expect.objectContaining({ path: ".gitattributes", message: "Review tracking rules" }),
    ]));
    const driver = "'" + path.join(resources, "agent", "crab").replaceAll("'", "'\\''") + "' filter-process";
    const tracked = ["verified.lfs", "verified.crab"];
    const linked = jobs[0].cwd;
    writeFileSync(path.join(linked, ".gitattributes"), "*.bin -filter\nverified.lfs filter=lfs -text\nverified.crab filter=crab -text\n");
    for (const file of tracked) writeFileSync(path.join(linked, file), Buffer.alloc(2 * 1024 * 1024, 51));
    git("-C", linked, "-c", "filter.crab.process=" + driver, "-c", "filter.lfs.process=" + driver,
      "-c", "filter.crab.required=true", "-c", "filter.lfs.required=true", "add", "--", ...tracked);
    writeFileSync(path.join(linked, "invalid.lfs"), lfs.replace("4096", "0"));
    const pointers = tracked.map(file => git("-C", linked, "show", ":" + file) + "\n");
    for (const [index, file] of tracked.entries()) writeFileSync(path.join(linked, file), pointers[index]);
    await command("review task0");
    const storage = page.getByRole("dialog", { name: /task0/ });
    await storage.getByText(/Verify large files/).click();
    await storage.getByRole("button", { name: "Verify content" }).click();
    await expect(storage.getByText("Available · verified", { exact: true })).toHaveCount(2, { timeout: 45000 });
    await expect(storage.getByText("Integrity failure", { exact: true })).toBeVisible();
    await storage.screenshot({ path: test.info().outputPath("verified-storage.png") });
    for (const [index, file] of tracked.entries()) expect(readFileSync(path.join(linked, file), "utf8")).toBe(pointers[index]);
    await storage.getByText(/Inspect storage ·/).click();
    await expect(storage).toContainText("Malformed Crab/Xet pointer");
    await storage.screenshot({ path: test.info().outputPath("storage-warning.png") });
    await storage.getByRole("button", { name: "Ask agent to fix" }).first().click();
    const followUp = page.getByRole("dialog", { name: /Follow-up for task0/ });
    await expect(followUp.getByRole("textbox")).toHaveValue(/Check tracking/);
    await expect(followUp.getByRole("textbox")).toBeFocused();
    await page.keyboard.press("Escape");
    git("-C", jobs[0].cwd, "restore", "image.dat", "weights.bin");
    git("-C", linked, "restore", "--staged", "--", ...tracked);
    for (const file of [...tracked, "invalid.lfs"]) rmSync(path.join(linked, file));
    rmSync(path.join(jobs[0].cwd, ".gitattributes"));
    {
      const failing = { ...build, cmd: { argv: ["node", "-e", "console.error('fixture-failure');process.exit(1)"] } };
      writeFileSync(path.join(jobs[0].cwd, "test.workflow.yaml"), JSON.stringify({ stages: { build: failing } }));
      await command("workflow run test.workflow.yaml --stage build --agent task0", true);
      await expect.poll(async () => (await command("checks task0 --failed")).checks, { timeout: 25000 })
        .toMatchObject([{ status: "failed", stages: ["build"] }]);
      await command("review task0");
      await storage.getByRole("button", { name: "Ask Codex to fix" }).click();
      const message = followUp.getByRole("textbox");
      await expect(message).toHaveValue(/test.workflow.yaml stage build/);
      expect(await message.inputValue()).toContain(commit.sha);
      await message.fill((await message.inputValue()).replace("Diagnose and fix", "Diagnose only") +
        " Do not edit files or use tools. Reply exactly acknowledged.");
      await followUp.getByRole("button", { name: "OK" }).click();
      const confirm = page.getByRole("alertdialog");
      await expect(confirm).toContainText(sessions[0]);
      await expect(confirm).toContainText("stage build");
      await confirm.getByRole("button", { name: "Confirm" }).click();
      // Confirmation closes before the resumed task replaces its exited tab.
      await expect.poll(async () => (await command("status task0")).tasks?.length, { timeout: 60000 }).toBe(3);
      const reply = await command("wait task0 --timeout 35");
      expect(reply.text).toBe(live ? "acknowledged" : "recalled-" + words[0]);
      expect((await command("status task0")).session).toEqual(sessions[0]);
      git("-C", jobs[0].cwd, "restore", "test.workflow.yaml");
    }
    const check = await command("workflow run test.workflow.yaml --stage build --agent task0", true);
    expect(check.head).toBe(commit.sha);
    await expect.poll(async () => (await command("checks task0")).status, { timeout: 25000 }).toBe("passed");
    expect((await command("checks task0 --failed")).checks).toEqual([]);
    await app.close({ persist: true });
    app = await launch();
    page = await app.firstWindow();
    await expect(input()).toBeVisible({ timeout: 20000 });
    expect((await command("checks " + jobs[0].runId)).status).toBe("passed");
    await command("review " + jobs[0].runId);
    const review = page.getByRole("dialog", { name: /task0/ });
    await expect(review).toContainText("Checks passed");
    // Keep both the Git push and the forge publication on this machine.
    const remote = path.join(root, "origin.git");
    git("init", "--bare", remote);
    const posts: unknown[] = [];
    const forge = createServer(async (request, response) => {
      response.setHeader("content-type", "application/json");
      if (request.method !== "POST" || !request.url?.endsWith("/pulls")) return response.end("[]");
      let body = "";
      for await (const chunk of request) body += chunk;
      const pr = JSON.parse(body);
      posts.push(pr);
      response.end(JSON.stringify({ ...pr, number: 53, state: "open", html_url: "https://example.invalid/pull/53",
        created_at: "", updated_at: "", head: { ref: pr.head }, base: { ref: pr.base } }));
    });
    forge.listen(0, "127.0.0.1");
    await once(forge, "listening");
    try {
      const address = forge.address();
      if (!address || typeof address === "string") throw new Error("Local forge unavailable");
      const url = "http://127.0.0.1:" + address.port;
      git("remote", "add", "origin", url + "/team/repo.git");
      git("remote", "set-url", "--push", "origin", remote);
      const config = path.join(repo, ".crab", "desktop", "settings.json");
      writeFileSync(config, JSON.stringify({ forge_provider: "github", forge_owner: "team", forge_name: "repo", forge_base_url: url, forge_token: "local-fixture" }));
      await review.getByRole("button", { name: "Create PR" }).click();
      const draft = page.getByRole("dialog", { name: "Create Pull Request" });
      await expect(draft.locator("#pr-body")).toHaveValue(/Workflow checks · passed/);
      await expect(draft.locator("#pr-body")).not.toHaveValue(new RegExp(words.join("|")));
      await draft.locator("#pr-title").fill("Verified change");
      await draft.screenshot({ path: test.info().outputPath("pr-draft.png") });
      const publish = draft.getByRole("button", { name: "Push and create" });
      await publish.click();
      const approval = page.getByRole("alertdialog");
      await expect(approval).toContainText("Push to origin/");
      await approval.getByRole("button", { name: "Cancel" }).click();
      await expect(publish).toBeEnabled();
      expect(git("-C", remote, "branch", "--list")).toBe("");
      expect(posts).toHaveLength(0);
      await publish.click();
      await approval.getByRole("button", { name: "Confirm" }).click();
      await expect(review).toContainText("Pull request #53 created", { timeout: 20000 });
      const branch = git("-C", jobs[0].cwd, "branch", "--show-current");
      expect(git("-C", remote, "rev-parse", branch)).toBe(commit.sha);
      expect(posts).toMatchObject([{ title: "Verified change", head: branch, base: "main", draft: true }]);
      rmSync(config);
      git("remote", "remove", "origin");
    } finally { forge.close(); }
    const runChecks = review.getByRole("button", { name: "Run checks" });
    await expect(runChecks).toBeEnabled();
    if (!live) {
      await runChecks.click();
      const approval = page.getByRole("alertdialog");
      await expect(approval).toContainText(commit.sha);
      await approval.getByRole("button", { name: "Cancel" }).click();
      await expect(review.getByRole("alert")).toContainText("Workflow declined");
    }
    await page.keyboard.press("Escape");
    expect(readFileSync(path.join(jobs[0].cwd, "result"), "utf8")).toBe("built");
    writeFileSync(path.join(jobs[0].cwd, "marker.txt"), "later");
    expect((await command("checks " + jobs[0].runId)).status).toBe("stale");
    git("-C", jobs[0].cwd, "restore", "marker.txt");
    rmSync(path.join(jobs[0].cwd, "result"));
    for (const file of [".crab/cache", ".crab/workflow", ".gitignore", "crab.lock"]) {
      rmSync(path.join(jobs[0].cwd, file), { recursive: true, force: true });
    }
    expect(commit.subject).toBe("codex change");
    expect((await command("diff " + jobs[0].runId + " codex.txt --committed")).patch).toContain("+content");
    writeFileSync(path.join(repo, "marker.txt"), "manual edit");
    await expect(command("merge " + jobs[0].runId)).rejects.toThrow("Commit or stash");
    writeFileSync(path.join(repo, "marker.txt"), "parent");
    expect((await command("merge " + jobs[0].runId, true)).head).toBe(commit.sha);
    expect(readFileSync(path.join(repo, "codex.txt"), "utf8")).toBe("content\n");
    const [other] = await command("commits " + jobs[1].runId);
    expect(await command("review " + jobs[0].runId + " --summary")).toMatchObject({ readiness: "Integrated" });
    await command("cherry-pick " + jobs[1].runId + " " + other.sha, true);
    expect(readFileSync(path.join(repo, "claude.txt"), "utf8")).toBe("content\n");
    // A recognized forge previously caused review to persist ignored settings,
    // so even a clean worktree failed the subsequent removal check.
    git("remote", "add", "origin", "https://github.com/example/repo.git");
    await command("review " + jobs[1].runId + " --summary");
    expect(existsSync(path.join(jobs[1].cwd, ".crab/desktop/settings.json"))).toBe(false);
    git("remote", "remove", "origin");
    await command("discard " + jobs[1].runId, true);
    expect(existsSync(jobs[1].cwd)).toBe(false);
    const branch = git("-C", jobs[0].cwd, "branch", "--show-current");
    await page.getByRole("navigation", { name: "Primary" }).getByRole("button", { name: "Git", exact: true }).click();
    await page.getByRole("navigation", { name: "Git", exact: true }).getByRole("button", { name: "Worktrees", exact: true }).click();
    await expect(page.getByText("Codex · task0 · Merged", { exact: true })).toBeVisible();
    const cleanup = page.getByRole("button", { name: "Clean up merged…" });
    await cleanup.click();
    const confirmation = page.getByRole("alertdialog");
    await expect(confirmation).toContainText(branch);
    const lateEdit = path.join(jobs[0].cwd, "late.txt");
    writeFileSync(lateEdit, "local");
    await confirmation.getByRole("button", { name: "Confirm" }).click();
    await expect(page.getByText(/contains changes or ignored files/).first()).toBeVisible();
    expect(readFileSync(lateEdit, "utf8")).toBe("local");
    rmSync(lateEdit);
    await cleanup.click();
    await confirmation.getByRole("button", { name: "Confirm" }).click();
    await expect.poll(() => existsSync(jobs[0].cwd)).toBe(false);
    expect(git("rev-parse", branch)).toBe(commit.sha);
    await terminal().click();
    expect((await command("workflow validate test.workflow.yaml")).valid).toBe(true);
    expect(await command("workflow graph test.workflow.yaml")).toBeTruthy();
    expect((await command("workflow status test.workflow.yaml")).stages).toHaveLength(1);
    const before = await command("events --once");
    expect(before.cursor).toMatch(/^[a-f0-9-]{36}$/);
    await input().focus();
    await page.keyboard.type("crab agent events --after " + before.cursor + " > ../watch & watcher=$!");
    await page.keyboard.press("Enter");
    expect((await command("workflow explain test.workflow.yaml")).stages[0].name).toBe("build");
    await command("show workflow test.workflow.yaml --stage build");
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
    expect((await command("context --selection")).stage).toBe("build");
    const [run] = await command("workflow runs");
    expect(run.status).toBe("done");
    expect((await command("workflow logs " + run.run_id + " --stage build", true)).lines.length).toBeGreaterThan(0);
    const progress = await command("events --once");
    expect(progress.events).toContainEqual(expect.objectContaining({ type: "workflow", path: "test.workflow.yaml", stage: "build", status: "done" }));
    expect((await command("context --storage")).count).toBe(2);
    expect(await command("storage compare image.dat")).toMatchObject({ head: { kind: "lfs", size: 4096 },
      index: { kind: "lfs" }, working: { kind: "lfs", valid: true }, transferBytes: null });
    expect((await command("storage inspect image.dat")).kind).toBe("lfs");
    expect((await command("storage inspect weights.bin")).kind).toBe("crab");
    expect((await command("storage estimate")).logicalBytes).toBe(4608);
    expect((await command("storage estimate image.dat")).logicalBytes).toBe(4096);
    writeFileSync(path.join(repo, "image.dat"), lfs.replace("4096", "4097"));
    expect((await command("storage changes")).files[0].path).toBe("image.dat");
    writeFileSync(path.join(repo, "image.dat"), lfs);
    await command("show large-files --path image.dat");
    await expect(page.getByRole("button", { name: "Show all files", exact: true })).toBeVisible();
    const ask = page.getByRole("button", { name: "Ask Agent", exact: true });
    const openPresets = async () => {
      await ask.first().click();
      await page.locator("[data-agent-composer]").getByRole("button", { name: "Run options" }).click();
      await page.getByRole("button", { name: "Agent terminal presets", exact: true }).click();
    };
    await openPresets();
    await expect(page.getByRole("menuitem", { name: /Codex/ })).toBeVisible();
    await expect(page.getByRole("menuitem", { name: /Claude/ })).toBeVisible();
    await page.keyboard.press("Escape");
    await page.getByRole("button", { name: "New task", exact: true }).click();
    await page.getByRole("button", { name: "Hide agent composer" }).click();
    await terminal().click();
    await command("show commit " + commit.sha);
    await expect(page.getByText("codex change", { exact: true }).first()).toBeVisible();
    await expect(ask.first()).toBeVisible();
    if (!live) {
      await openPresets();
      await page.getByRole("menuitem", { name: /Codex/ }).click();
      const selected = path.join(root, "active-diff");
      await expect.poll(() => existsSync(selected) && readFileSync(selected, "utf8"), { timeout: 15000 }).toContain(commit.sha);
      expect(JSON.parse(readFileSync(selected, "utf8"))).toMatchObject({ comparison: "commit", head: commit.sha });
    }
    await terminal().click();
    await command("show file marker.txt");
    await expect(page.getByText("marker.txt", { exact: true }).first()).toBeVisible();
    await terminal().click();
    git("switch", "-qc", "topic");
    writeFileSync(path.join(repo, "marker.txt"), "topic");
    git("commit", "-qam", "topic");
    git("switch", "-q", "main");
    writeFileSync(path.join(repo, "marker.txt"), "main");
    git("commit", "-qam", "main");
    expect(() => git("merge", "topic")).toThrow();
    expect((await command("conflicts")).files[0].path).toBe("marker.txt");
    expect((await command("conflicts --file marker.txt")).sides.incoming.characters).toBe(5);
    await command("show conflicts");
    await expect(ask.first()).toBeVisible();
    if (!live) {
      await openPresets();
      await page.getByRole("menuitem", { name: /Claude/ }).click();
      const conflicts = path.join(root, "conflicts");
      await expect.poll(() => existsSync(conflicts) && readFileSync(conflicts, "utf8").includes("marker.txt"), { timeout: 15000 }).toBe(true);
    }
    expect(git("diff", "--name-only", "--diff-filter=U")).toBe("marker.txt");
  } finally {
    await app.close();
    try { await closeFixtureDaemon(profile); }
    finally { rmSync(root, { recursive: true, force: true }); }
  }
});
