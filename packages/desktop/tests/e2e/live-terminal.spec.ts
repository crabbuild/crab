import { test, expect } from "@playwright/test";
import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, mkdirSync, writeFileSync, readFileSync, rmSync } from "node:fs";
import { randomUUID } from "node:crypto";
import { homedir, tmpdir } from "node:os";
import path from "node:path";
import { desktopApp } from "./native-app";
import { call, closeFixtureDaemon, packagedExecutable } from "./packaged-app";

test("installed agent CLIs report from separate background worktrees", () => liveTerminal());
for (const agent of ["codex", "claude"] as const) {
  test("interactive resume with " + agent, () => liveTerminal(agent));
}

async function liveTerminal(interactiveAgent?: "codex" | "claude") {
  test.skip(process.env.CRAB_LIVE_AGENTS !== "1" || process.platform === "win32", "Uses signed-in local CLI accounts and provider quota");
  test.setTimeout(480_000);
  const model = process.env.CRAB_TEST_CODEX_MODEL;
  if (model && !/^[\w.-]+$/.test(model)) throw new Error("Invalid test model");
  const root = mkdtempSync(path.join(tmpdir(), "crab-live-"));
  const repo = path.join(root, "repo");
  const home = path.join(root, "home");
  const settings = path.join(root, "settings.json");
  const clients = ["codex", "claude"];
  mkdirSync(repo);
  mkdirSync(home);
  const git = (cwd: string, ...args: string[]) => execFileSync("git", args, { cwd, encoding: "utf8" }).trim();
  git(repo, "init", "--initial-branch=main");
  const committed = randomUUID().slice(0, 8);
  writeFileSync(path.join(repo, "marker.txt"), committed);
  git(repo, "add", "marker.txt");
  git(repo, "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false", "commit", "-m", "Fixture");
  writeFileSync(path.join(repo, "marker.txt"), "dirty");
  // Only the two installed clients need the signed-in home. Keep Desktop,
  // its Git checkout and its parent shell inside the disposable profile.
  const config = (binary: string) => ({
    binaryPath: execFileSync("which", [binary], { encoding: "utf8" }).trim(),
    env: { HOME: homedir() },
  });
  writeFileSync(settings, JSON.stringify({ orchestratorAgentConfigs: {
    codex: { ...config("codex"), extraArgs: ["--sandbox", "workspace-write"] }, "claude-code": config("claude"),
  }}));
  const env = Object.fromEntries(Object.entries(process.env).filter(([k]) => !k.startsWith("CODEX_") || k === "CODEX_HOME"));
  const app = await desktopApp.launch({
    executablePath: packagedExecutable(), args: ["--user-data-dir=" + path.join(root, "profile")],
    env: { ...env, HOME: home, USERPROFILE: home, CRAB_DESKTOP_SETTINGS_PATH: settings, CRAB_PTY_MODE: "in-process", CRAB_CACHE_DIR: path.join(root, "cache") },
  });
  try {
    const page = await app.firstWindow();
    await page.getByRole("button", { name: "Skip", exact: true }).click();
    await page.getByRole("button", { name: "No thanks", exact: true }).click();
    const handle = await call(page, "open_local", { repo_id: "live", path: repo });
    await page.evaluate(detail => window.dispatchEvent(new CustomEvent("crab:repo-opened", { detail })), { handle, path: repo });
    await page.getByRole("navigation", { name: "Primary" }).getByRole("button", { name: "Terminal", exact: true }).click();
    const terminal = page.locator("textarea[aria-label='Terminal input']:visible").first();
    let i = 0;
    async function run(cmd: string, approve = false) {
      const dest = "proof" + ++i;
      await terminal.focus();
      await page.keyboard.type(cmd + " > pending 2>stderr || cp stderr pending; mv pending " + dest);
      await page.keyboard.press("Enter");
      const f = path.join(repo, dest);
      if (approve) {
        const confirm = page.getByRole("alertdialog").getByRole("button", { name: "Confirm" });
        await expect.poll(async () => existsSync(f) && readFileSync(f, "utf8").length > 0 || await confirm.isVisible(), { timeout: 30000 }).toBe(true);
        if (await confirm.isVisible()) await confirm.click();
      }
      await expect.poll(() => existsSync(f) && readFileSync(f, "utf8").trim().length > 0, { timeout: 40000 }).toBe(true);
      const output = readFileSync(f, "utf8").trim();
      if (approve && !output.startsWith("{")) throw new Error(output.slice(0, 200));
      if (output.startsWith("{") && JSON.parse(output).code) throw new Error(JSON.parse(output).message);
      return output;
    }
    if (interactiveAgent) {
      const name = "check-" + interactiveAgent;
      const word = randomUUID().slice(0, 8);
      const provider = interactiveAgent === "codex" ? "Codex" : "Claude Code";
      const selected = interactiveAgent === "codex" && model ? "--model " + model + " " : "";
      await run("crab agent run --bg --name " + name + " " + selected + interactiveAgent +
        " 'Remember the word " + word + " for my next question. Answer ready-" + word + ". Do not edit files or use tools.'", true);
      const taskTabs = page.locator("[data-tab-id][data-session-type]");
      const original = taskTabs.filter({ hasText: name }).first();
      await expect(original.locator('[data-program-state="done"]')).toBeVisible({ timeout: 100000 });
      await original.click();
      const header = page.getByRole("navigation", { name: "Agent task" });
      const resume = header.getByRole("button", { name: "Resume in " + provider });
      await expect(resume).toBeVisible();
      await page.screenshot({ path: test.info().outputPath(name + "-finished.png") });
      const alternatives = (await page.evaluate(() => window.crab.termAgentList()))
        .filter(agent => agent.available && agent.name !== provider);
      if (alternatives.length) {
        await header.getByRole("button", { name: "Open " + name + " with another agent" }).click();
        await expect(page.getByRole("menuitem")).toHaveText(alternatives.map(agent => agent.name));
        await page.screenshot({ path: test.info().outputPath(name + "-agents.png") });
        await page.keyboard.press("Escape");
      }
      const capture = await page.evaluateHandle(() => {
        const data = new Map<string, string>();
        const stop = window.crab.onTermData(({ id, data: chunk }) => data.set(id, ((data.get(id) ?? "") + chunk).slice(-200000)));
        return { data, stop };
      });
      await resume.click();
      const interactive = taskTabs.filter({ hasText: provider + " · " + name });
      await expect(interactive).toHaveCount(1);
      const id = await interactive.getAttribute("data-tab-id");
      const contains = (value: string) => capture.evaluate(({ data }, { id, value }) =>
        (data.get(id ?? "") ?? "").replace(/\x1b\[[0-9;?]*[a-zA-Z]|\s/g, "").includes(value.replace(/\s/g, "")), { id, value });
      try {
        const trust = interactiveAgent === "codex" ? "Trust and continue" : "Yes, I trust this repository";
        await expect.poll(async () => await contains(word) || await contains(trust), { timeout: 30000 }).toBe(true);
        if (!await contains(word)) {
          // Only accept the trust prompt for this test's disposable repository.
          expect(await contains(path.basename(root))).toBe(true);
          await terminal.focus();
          if (interactiveAgent === "claude") {
            // Wait for the picker to finish painting before moving its selection.
            await expect.poll(() => contains("enter to confirm")).toBe(true);
            await page.keyboard.press("ArrowDown", { delay: 200 });
          }
          await page.keyboard.press("Enter");
          await expect.poll(() => contains(word), { timeout: 30000 }).toBe(true);
        }
        await header.getByRole("button", { name, exact: true }).click();
        await header.getByRole("button", { name: "Show " + provider }).click();
        await expect(interactive).toHaveCount(1);
        await terminal.focus();
        // Pace keystrokes so the provider can distinguish Enter from a pasted newline.
        await page.keyboard.type("Reply only memory-WORD using the word from before. No tools.", { delay: 45 });
        await page.keyboard.press("Enter");
        // A TUI can repaint the answer in fragments. Search the rendered buffer.
        await page.getByRole("button", { name: "Find", exact: true }).click();
        const search = page.getByPlaceholder("Search terminal…");
        await search.fill("memory-" + word);
        await expect.poll(async () => {
          await search.press("Enter");
          return page.getByText("Match found", { exact: true }).isVisible();
        }, { timeout: 65000 }).toBe(true);
        await search.press("Escape");
        console.log(provider, "interactive recall passed");
      } finally {
        await page.screenshot({ path: test.info().outputPath(name + "-interactive.png") });
        await capture.evaluate(({ stop }) => stop());
        await capture.dispose();
      }
      return;
    }
    expect(await run("crab status --help")).toContain("crab status");
    const cli = "crab agent ";
    expect(await run(cli + "--skill")).toContain("crab agent run --bg");
    const jobs: Array<{name: string; word: string; cwd: string}> = [];
    for (const client of clients) {
      expect(JSON.parse(await run(cli + "provider check " + client))).toMatchObject({
        available: true, compatibility: "supported", auth: "signed-in",
      });
      const name = "check-" + client;
      const word = randomUUID().slice(0, 8);
      const selected = client === "codex" && model ? "--model " + model + " " : "";
      const job = JSON.parse(await run(cli + "run --bg --name " + name + " " + selected + client +
        " 'This is a messaging test. Run crab agent ask parent \"Which word?\" once. Read marker.txt here and the answer from crab agent receive (retry if empty). Acknowledge it with crab agent ack followed by the exact questionId. Use crab agent send parent to send exactly MARKER-WORD, replacing both placeholders. On success, return only sent in your final answer. Do not edit anything. If a command fails, state the error and finish.'", true));
      expect(git(job.cwd, "branch", "--show-current")).toEqual(job.branch);
      expect(readFileSync(path.join(job.cwd, "marker.txt"), "utf8")).toBe(committed);
      jobs.push({ name, word, cwd: job.cwd });
    }
    expect(jobs[0].cwd).not.toBe(jobs[1].cwd);
    const states: Array<{ state: string }> = JSON.parse(await run(cli + "list"));
    expect(states).toHaveLength(2);
    expect(states.some(job => job.state === "running")).toBe(true);
    console.log("Two worktrees launched", states.map(job => job.state));
    for (const job of jobs) {
      const { question } = JSON.parse(await run(cli + "wait " + job.name + " --timeout 35"));
      expect(question?.id).toBeTruthy();
      expect(JSON.parse(await run(cli + "reply " + job.name + " " + question.id + " " + job.word)))
        .toEqual({ queued: true, questionId: question.id });
    }
    await page.keyboard.press("Control+Backquote");
    await expect(terminal).toBeHidden();
    const finished = page.locator('[data-program-state="done"],[data-program-state="error"],[data-program-state="unreported"],[data-program-state="messagingFailed"]');
    await expect(finished).toHaveCount(2, { timeout: 180_000 });
    await page.keyboard.press("Control+Backquote");
    await expect(terminal).toBeVisible();
    for (const job of jobs) {
      const tab = page.locator("[data-tab-id]").filter({ hasText: job.name });
      if (await tab.locator("[data-program-state]").textContent() !== "Done") {
        const { received, queued, replied, messageFailure, question } = JSON.parse(await run(cli + "messages " + job.name));
        console.log(job.name, { received, queued, replied, messageFailure, acknowledged: !!question?.acknowledgedAt });
      }
      await expect(tab.locator("[data-program-state]"), job.name).toHaveText("Done");
    }
    expect(JSON.parse(await run(cli + "wait --attention --timeout 5")).reason).toBe("report");
    expect(JSON.parse(await run(cli + "wait --all --timeout 5")).reason).toBe("all");
    expect(JSON.parse(await run(cli + "tree")).children).toHaveLength(2);
    expect(JSON.parse(await run(cli + "attention --json"))).toHaveLength(2);
    expect(JSON.parse(await run(cli + "review check-codex --summary"))).toMatchObject({ readiness: "No changes" });
    const toggle = page.getByRole("button", { name: "Toggle agent navigator" });
    await toggle.click();
    const rail = page.getByRole("complementary", { name: "Agent navigator" });
    await expect(rail).toContainText("check-claude");
    await rail.screenshot({ path: test.info().outputPath("live-navigator.png") });
    await rail.getByRole("button", { name: "Collapse tasks" }).click();
    await expect(rail.getByText("check-claude")).toBeHidden();
    await rail.getByRole("button", { name: "Expand tasks" }).click();
    await run(cli + "peek check-codex");
    const preview = page.getByRole("dialog", { name: /check-codex/ });
    await expect(preview.getByRole("button", { name: "Pin in split" })).toBeVisible();
    await expect(preview).toContainText("Retrieved");
    await expect(preview).toContainText("Acknowledged");
    await expect(preview).toContainText("Replied");
    await expect(preview.getByRole("button", { name: "Resume with message" })).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(preview).toBeHidden();
    await page.keyboard.press("Meta+Shift+j");
    await expect(page.getByRole("navigation", { name: "Agent task" })).toBeVisible();
    await page.keyboard.press("Meta+Shift+ArrowDown");
    await page.keyboard.press("Meta+Shift+ArrowUp");
    await expect(page.getByRole("navigation", { name: "Agent task" })).toBeHidden();
    await toggle.click();
    const reports: Array<{ from: string; text: string }> = JSON.parse(await run(cli + "receive"));
    console.log("Reports", reports.map(message => message.from));
    expect.soft(reports).toHaveLength(jobs.length);
    for (const job of jobs) {
      const status = JSON.parse(await run(cli + "wait " + job.name));
      expect(JSON.parse(await run(cli + "status " + job.name))).toMatchObject({
        cwd: job.cwd, state: "exited", unread: 0, reported: true,
      });
      expect(JSON.parse(await run(cli + "changes " + job.name))).toMatchObject({
        cwd: job.cwd, shared: false, committed: [], working: [],
      });
      console.log(job.name, "exit", status.exitCode);
      expect.soft(JSON.parse(await run(cli + "messages " + job.name))).toMatchObject({
        queued: 0, received: 1, replied: 1, question: { acknowledgedAt: expect.any(Number) },
        deliveries: [{ id: expect.any(String), receivedAt: expect.any(Number), state: "acknowledged", acknowledgedAt: expect.any(Number) }],
        lastQueuedAt: expect.any(Number), lastReceivedAt: expect.any(Number), lastRepliedAt: expect.any(Number),
      });
      expect.soft(status).toMatchObject({ exitCode: 0, reported: true });
      expect.soft(reports).toContainEqual({ from: job.name, text: committed + "-" + job.word });
    }
    // Only the chosen tracked patch can enter a separate agent's checkout.
    const selectedWord = randomUUID().slice(0, 8);
    writeFileSync(path.join(jobs[0].cwd, "marker.txt"), selectedWord + "\n");
    writeFileSync(path.join(jobs[0].cwd, "unrelated"), "private");
    await run(cli + "review check-codex");
    const firstReview = page.getByRole("dialog", { name: /check-codex/ });
    await expect(firstReview).toContainText("Recheck changes");
    await firstReview.getByText("marker.txt", { exact: true }).first().click();
    await firstReview.getByRole("button", { name: /Ask Claude Code to review file/ }).click();
    const handoff = page.getByRole("dialog", { name: /Review check-codex with claude/ });
    await expect(handoff.getByRole("textbox")).toHaveValue(/findings/);
    await handoff.getByRole("textbox").fill('Read marker.txt. Return only JSON {"findings":[{"path":"marker.txt","line":1,"severity":"issue","message":"WORD"}]} replacing WORD with the exact file contents (trim whitespace). Do not send a separate report or edit files.');
    await handoff.getByRole("button", { name: "OK" }).click();
    const confirm = page.getByRole("alertdialog");
    await expect(confirm).toContainText("+" + selectedWord);
    await expect(confirm).not.toContainText("private");
    await confirm.getByRole("button", { name: "Confirm" }).click();
    const transfer = page.locator("[data-tab-id]").filter({ hasText: "review-" });
    await expect(transfer.locator('[data-program-state="done"],[data-program-state="error"],[data-program-state="messagingFailed"],[data-program-state="unreported"]')).toBeVisible({ timeout: 90000 });
    await expect(transfer.locator("[data-program-state]")).toHaveText("Done");
    const handed = JSON.parse(await run(cli + "list")).find((item: { name: string }) => item.name.startsWith("review-"));
    expect(handed.agent).toBe("claude");
    expect(handed.cwd).not.toBe(jobs[0].cwd);
    expect(existsSync(path.join(handed.cwd, "unrelated"))).toBe(false);
    expect(JSON.parse(await run(cli + "receive"))).toMatchObject([{ text: expect.stringContaining(selectedWord) }]);
    expect(JSON.parse(await run(cli + "review check-codex --summary")).openFindings).toBe(1);
    await run(cli + "review check-codex");
    await expect(firstReview).toContainText("Review findings · 1 open");
    await firstReview.getByRole("button", { name: "Dismiss", exact: true }).click();
    await expect(firstReview).toContainText("Review findings · 0 open");
    await firstReview.getByRole("button", { name: /dismissed · Reopen/ }).click();
    await firstReview.getByRole("button", { name: "marker.txt:1" }).click();
    await expect(firstReview.locator("diffs-container")).toContainText(selectedWord);
    await expect(firstReview.locator("diffs-container").getByRole("button", { name: "Ask to fix" })).toBeVisible();
    await firstReview.screenshot({ path: test.info().outputPath("inline-review.png") });
    await firstReview.getByRole("button", { name: "Resolve", exact: true }).click();
    await expect(firstReview).toContainText("Review findings · 0 open");
    await page.keyboard.press("Escape");
    expect(JSON.parse(await run(cli + "review check-codex --summary")).openFindings).toBe(0);
    const provenance = async () => JSON.parse(await run(cli + "review check-codex --summary")).review;
    expect(await provenance()).toMatchObject({ reviewerId: handed.runId, agent: "claude", status: "Reported", scope: "Working patch", file: "marker.txt" });
    writeFileSync(path.join(jobs[0].cwd, "marker.txt"), "different patch\n");
    expect(await provenance()).toMatchObject({ status: "Outdated" });
    await run(cli + "review check-codex");
    await expect(firstReview).toContainText("Claude Code review · Outdated");
    await expect(firstReview.getByRole("button", { name: "Request re-review" })).toBeVisible();
    await firstReview.screenshot({ path: test.info().outputPath("outdated-review.png") });
    await page.keyboard.press("Escape");
    await transfer.hover();
    await transfer.getByRole("button", { name: "Close terminal" }).click();
    await expect(transfer).toHaveCount(0);
    // A different parent can see conflicting paths, never another parent's inbox.
    const tabs = page.locator("[data-tab-id][data-session-type]");
    const before = await tabs.count();
    await page.getByRole("button", { name: "New terminal", exact: true }).click();
    await expect(tabs).toHaveCount(before + 1);
    expect(JSON.parse(await run(cli + "list"))).toEqual([]);
    const peer = JSON.parse(await run(cli + "run --bg --name reviewer claude 'Respond exactly ready. Do not edit or use tools.'", true));
    await expect(finished).toHaveCount(3, { timeout: 90000 });
    for (const task of [jobs[0], peer]) writeFileSync(path.join(task.cwd, "common.txt"), "overlap");
    const review = JSON.parse(await run(cli + "changes reviewer"));
    expect(review.overlaps).toMatchObject([{ name: jobs[0].name, paths: ["common.txt"] }]);
    expect(JSON.parse(await run(cli + "receive"))).toEqual([{ from: "reviewer", text: "ready" }]);
    await run(cli + "review reviewer");
    await expect(page.getByRole("dialog", { name: /reviewer/ })).toContainText("Overlaps " + jobs[0].name);
    expect(readFileSync(path.join(repo, "marker.txt"), "utf8")).toBe("dirty");
    expect(git(repo, "branch", "--show-current")).toBe("main");

    await page.keyboard.press("Escape");
    const staged = randomUUID().slice(0, 8);
    writeFileSync(path.join(repo, "marker.txt"), staged + "\n");
    git(repo, "add", "marker.txt");
    writeFileSync(path.join(repo, "marker.txt"), "unstaged");
    await run(cli + "show changes");
    await page.getByRole("button", { name: "Ask about staged changes", exact: true }).click();
    await page.locator("[data-agent-composer]").getByRole("button", { name: "Run options" }).click();
    await page.getByRole("button", { name: "Agent terminal presets", exact: true }).click();
    await page.getByRole("menuitem", { name: "Work in isolated worktree" }).hover();
    await page.getByRole("menuitem", { name: /Start .*Claude/ }).click();
    const task = page.getByRole("dialog", { name: /Task for claude/ });
    await task.getByRole("textbox").fill("Read marker.txt. Return only its contents, without editing or publishing anything.");
    await task.getByRole("button", { name: "OK" }).click();
    const approval = page.getByRole("alertdialog");
    await expect(approval).toContainText("+" + staged);
    await expect(approval).not.toContainText("unstaged");
    await approval.getByRole("button", { name: "Confirm" }).click();
    const helper = tabs.filter({ hasText: "staged-" });
    await expect(helper.locator('[data-program-state="done"]')).toBeVisible({ timeout: 90000 });
    await helper.hover();
    await helper.getByRole("button", { name: "Close terminal" }).click();
    await expect(helper).toHaveCount(0);
    expect(JSON.parse(await run(cli + "receive"))).toMatchObject([{ runId: expect.stringMatching(/^@/), text: staged }]);
    expect(readFileSync(path.join(repo, "marker.txt"), "utf8")).toBe("unstaged");
    await run(cli + "run --bg --name paused claude 'Exercise interrupted delivery. Run crab agent ask parent \"Which check?\" once. Finish immediately with the word paused without waiting for an answer or editing files.'", true);
    const paused = tabs.filter({ hasText: "paused" });
    await expect(paused.locator('[data-program-state="messagingFailed"]')).toBeVisible({ timeout: 90000 });
    expect(JSON.parse(await run(cli + "messages paused"))).toMatchObject({ messagingFailed: true, messageFailure: "unanswered" });
    await run(cli + "peek paused");
    const interrupted = page.getByRole("dialog", { name: /paused/ });
    await expect(interrupted).toContainText("Exited with an open question");
    await interrupted.screenshot({ path: test.info().outputPath("delivery-recovery.png") });
    await interrupted.getByRole("button", { name: "Resume with message" }).click();
    const recover = page.getByRole("dialog", { name: /Follow-up for paused/ });
    await expect(recover.getByRole("textbox")).toHaveValue(/Do not repeat completed actions/);
    await page.keyboard.press("Escape");
    await expect(recover).toBeHidden();
    expect(JSON.parse(await run(cli + "status paused")).state).toBe("exited");
    await toggle.click();
    await rail.getByRole("button", { name: "Peek at check-claude" }).click();
    await page.getByRole("button", { name: "Pin in split" }).click();
    await expect(page.locator("textarea[aria-label='Terminal input']:visible")).toHaveCount(2);
    await expect(page.getByRole("navigation", { name: "Agent task" })).toContainText("check-claude");
  } finally {
    await app.close();
    await closeFixtureDaemon(path.join(root, "profile"));
    rmSync(root, { recursive: true, force: true });
  }
}
