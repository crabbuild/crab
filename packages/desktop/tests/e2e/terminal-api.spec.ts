import { expect, test } from "@playwright/test";
import { execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { desktopApp } from "./native-app";
import { call, closeFixtureDaemon, packagedExecutable } from "./packaged-app";

test("terminal API launches isolated providers and resumes only the recorded conversation", async () => {
  test.skip(process.platform === "win32", "POSIX CLI fixtures");
  test.setTimeout(180_000);
  const root = mkdtempSync(path.join(tmpdir(), "crab-api-"));
  const repo = path.join(root, "repo");
  const home = path.join(root, "home");
  const settings = path.join(root, "settings.json");
  const profile = path.join(root, "profile");
  mkdirSync(home);
  mkdirSync(repo);
  const git = (...args: string[]) => execFileSync("git", args, { cwd: repo });
  git("init", "-q", "--initial-branch=main");
  writeFileSync(path.join(repo, "marker"), "clean");
  git("add", ".");
  git("-c", "user.email=test@example.invalid", "-c", "user.name=Test", "-c", "commit.gpgsign=false", "commit", "-qm", "base");
  writeFileSync(path.join(repo, "marker"), "dirty");

  const sessions = { antigravity: randomUUID(), opencode: "ses_0123456789abcdefghijklmnop", pi: randomUUID() };
  const agents = Object.keys(sessions) as (keyof typeof sessions)[];
  const orchestratorAgentConfigs = Object.fromEntries(agents.map(agent => {
    const binaryPath = path.join(root, agent);
    const id = sessions[agent];
    const option = agent === "antigravity" ? "--conversation" : "--session";
    const events = (text: string) => {
      const stream = agent === "antigravity" ? [{ event: "init", conversation_id: id },
        { event: "result", result: { conversation_id: id, status: "SUCCESS", response: text } }] :
        agent === "opencode" ? [{ type: "step_start", sessionID: id }, { type: "text", part: { text } },
          { type: "step_finish", part: { reason: "stop" } }] :
          [{ type: "session", id }, { type: "agent_end", messages: [{ role: "assistant", stopReason: "stop", content: [{ type: "text", text }] }] }];
      return stream.map(e => "echo '" + JSON.stringify(e) + "'").join("\n");
    };
    writeFileSync(binaryPath, `#!/bin/sh
set -eu
case "$*" in
  --version) echo "1.2.3"; exit ;;
  "run --help") echo "--format json"; exit ;;
esac
test "$(cat marker)" = clean
test "$(echo '{"method":"receive"}' | crab agent api)" = "[]"
case "$*" in
  *"${option} ${id}"*)
    ${events("resumed")}
    ;;
  *"ask about tracking"*)
    question=$(crab agent ask parent "LFS or Xet?" | sed -E 's/.*"id":[ ]*"([^"]+)".*/\\1/')
    while test ! -f ../answer-ready; do sleep 0.2; done
    crab agent receive | grep "$question" | grep Xet > answer
    crab agent ack "$question" > receipt
    ${events("answered")}
    ;;
  *"delegate checks"*)
    crab agent delegate specialist pi "inspect files" > delegated
    crab agent wait specialist | grep "specialist complete" > waited
    ${events("delegated")}
    ;;
  *"inspect files"*) ${events("specialist complete")} ;;
  *"fail once"*) echo original > saved; exit 3 ;;
  *"retry safely"*)
    test "$(cat saved)" = original
    ${events("recovered")}
    ;;
  *"Review the working patch"*)
    test "$(cat change)" = work
    ${events("reviewed")}
    ;;
  *"first task"*)
    echo work > change
    ${events("first")}
    ;;
  *) exit 1 ;;
esac
`, { mode: 0o755 });
    return [agent, { binaryPath }];
  }));
  writeFileSync(settings, JSON.stringify({ orchestratorAgentConfigs }));
  const app = await desktopApp.launch({
    executablePath: packagedExecutable(), args: ["--user-data-dir=" + profile],
    env: { ...process.env, HOME: home, USERPROFILE: home, CRAB_DESKTOP_SETTINGS_PATH: settings,
      CRAB_CACHE_DIR: path.join(root, "cache"), CRAB_PTY_MODE: "auto" },
  });
  try {
    const page = await app.firstWindow();
    await page.getByRole("button", { name: "Skip", exact: true }).click();
    await page.getByRole("button", { name: "No thanks", exact: true }).click();
    const handle = await call(page, "open_local", { repo_id: "api", path: repo });
    await page.evaluate(detail => window.dispatchEvent(new CustomEvent("crab:repo-opened", { detail })), { handle, path: repo });
    await page.getByRole("navigation", { name: "Primary" }).getByRole("button", { name: "Terminal", exact: true }).click();
    const terminal = page.locator("textarea[aria-label='Terminal input']:visible").first();
    let i = 0;
    async function api(method: string, params = {}, approve = false) {
      const name = "result" + ++i;
      const file = path.join(root, name);
      writeFileSync(path.join(root, "request"), JSON.stringify({ method, params }));
      await terminal.focus();
      await page.keyboard.type("crab agent api < ../request > ../pending 2>&1; mv ../pending ../" + name);
      await page.keyboard.press("Enter");
      if (approve) {
        const dialog = page.getByRole("alertdialog");
        await expect.poll(async () => existsSync(file) || await dialog.isVisible(), { timeout: 20000 }).toBe(true);
        if (await dialog.isVisible()) await dialog.getByRole("button", { name: "Confirm" }).click();
      }
      await expect.poll(() => existsSync(file), { timeout: 30000 }).toBe(true);
      return JSON.parse(readFileSync(file, "utf8"));
    }
    expect(await api("schema")).toMatchObject({ version: 1, methods: expect.arrayContaining([expect.objectContaining({ name: "run" })]) });
    expect(await api("capabilities")).toMatchObject({ agents: expect.arrayContaining(agents) });
    expect(await api("run", { name: "test", agent: "unknown", task: "test" })).toMatchObject({ code: "REQUEST_FAILED" });
    expect(await api("provider.check", { agent: "opencode" })).toMatchObject({ version: "1.2.3", compatibility: "supported", auth: "unknown" });
    const questionJob = await api("run", { agent: "opencode", name: "tracking", role: "storage", task: "ask about tracking", durable: true }, true);
    expect(questionJob).toMatchObject({ role: "storage", state: "running" });
    const target = questionJob.runId;
    expect(await api("wait", { target, timeout: 12 })).toMatchObject({ activity: "blocked", reported: false });
    const { question } = await api("messages", { target });
    expect(question.text).toBe("LFS or Xet?");
    const tab = page.locator("[data-tab-id][data-session-type]").first();
    await tab.hover();
    await tab.getByRole("button", { name: /Hide daemon terminal|Close terminal/ }).click();
    const close = page.getByRole("alertdialog");
    await close.getByRole("checkbox", { name: /Keep durable tasks/ }).check();
    await close.getByRole("button", { name: "Confirm" }).click();
    await expect(page.locator('[data-session-type="in-process"]').first()).toBeVisible();
    expect(await api("status", { target })).toMatchObject({ rebound: true, cwd: questionJob.cwd, activity: "blocked" });
    expect(await api("peek", { target })).toMatchObject({ opened: target });
    const peek = page.getByRole("dialog", { name: /tracking/ });
    await expect(peek).toContainText(question.text);
    await peek.getByRole("button", { name: "Answer", exact: true }).click();
    const answer = page.getByRole("dialog", { name: "Answer tracking" });
    await answer.getByRole("textbox").fill("Xet");
    await answer.getByRole("button", { name: "OK" }).click();
    await expect(peek).toContainText("Answered");
    await page.keyboard.press("Escape");
    expect(await api("reply", { target, questionId: question.id, text: "duplicate" })).toMatchObject({ code: "REQUEST_FAILED" });
    writeFileSync(path.join(root, "answer-ready"), "");
    expect(await api("wait", { target })).toMatchObject({ text: "answered" });
    expect(await api("messages", { target })).toMatchObject({
      question: { acknowledgedAt: expect.any(Number) },
      deliveries: [{ state: "acknowledged", questionId: question.id, acknowledgedAt: expect.any(Number) }],
    });
    const failed = await api("run", { name: "repair", agent: "pi", task: "fail once" }, true);
    expect(await api("wait", { target: failed.runId })).toMatchObject({ exitCode: 3 });
    const saved = path.join(failed.cwd, "saved");
    writeFileSync(saved, "user edit");
    expect(await api("retry", { target: failed.runId, task: "retry safely" })).toMatchObject({ code: "REQUEST_FAILED", message: expect.stringContaining("Local changes") });
    writeFileSync(saved, "original\n");
    expect(await api("retry", { target: failed.runId, task: "retry safely" }, true)).toMatchObject({ cwd: failed.cwd, runId: failed.runId });
    expect(await api("wait", { target: failed.runId })).toMatchObject({ text: "recovered" });
    const lead = await api("run", { name: "lead", agent: "pi", task: "delegate checks" }, true);
    const approval = page.getByRole("alertdialog");
    await expect(approval).toContainText("Requested by lead");
    await approval.getByRole("button", { name: "Confirm" }).click();
    expect(await api("wait", { target: lead.runId })).toMatchObject({ text: "delegated" });
    const snapshot = await api("events", { once: true, snapshot: true });
    expect(snapshot.snapshot.children).toContainEqual(expect.objectContaining({ name: "specialist", delegatedBy: lead.runId, cwd: expect.not.stringMatching(lead.cwd) }));
    const { cursor } = snapshot;
    for (const agent of agents) {
      const job = await api("run", { name: agent, agent, task: "first task", durable: agent === "opencode" }, true);
      expect(job).toMatchObject({ agent, name: agent, state: "running", branch: expect.stringMatching("^" + agent + "/") });
      const target = job.runId;
      expect(await api("wait", { target })).toMatchObject({ text: "first" });
      expect(await api("status", { target })).toMatchObject({ session: sessions[agent], exitCode: 0 });
      expect(await api("changes", { target })).toMatchObject({ untracked: [{ path: "change" }] });
      expect(await api("resume", { target, task: "second task" }, true)).toMatchObject({ agent, cwd: job.cwd });
      expect(await api("wait", { target })).toMatchObject({ text: "resumed" });
    }
    expect(await api("events", { once: true, after: cursor })).toMatchObject({ reset: false, events: expect.arrayContaining([
      expect.objectContaining({ type: "report", text: "resumed" }),
    ]) });
    expect(readFileSync(path.join(repo, "marker"), "utf8")).toBe("dirty");
    expect(existsSync(path.join(repo, "change"))).toBe(false);
    const request = { target: "pi", agent: "opencode", scope: "working", path: "change" };
    expect(await api("review.handoff", request)).toMatchObject({ code: "REQUEST_FAILED", message: expect.stringContaining("Stage new files") });
    execFileSync("git", ["add", "change"], { cwd: (await api("status", { target: "pi" })).cwd });
    const handoff = await api("review.handoff", request, true);
    expect(handoff).toMatchObject({ reviewOf: { file: "change", patch: expect.any(String) } });
    expect(await api("wait", { target: handoff.runId })).toMatchObject({ text: "reviewed" });
    expect(await api("review", { target: "pi", summary: true })).toMatchObject({
      openFindings: 0, review: { status: "Reported", reports: [{ reviewerId: handoff.runId, status: "Reported" }] },
    });
    expect(await api("review", { target: "pi" })).toMatchObject({ opened: expect.stringMatching(/^@/) });
    const review = page.getByRole("dialog", { name: /pi/ });
    await review.getByText("change", { exact: true }).first().click();
    const picker = review.getByRole("combobox", { name: "Review provider" });
    await expect(picker.getByRole("option", { name: "Pi", exact: true })).toHaveCount(0);
    await picker.selectOption({ label: "OpenCode" });
    await review.getByRole("button", { name: "Ask OpenCode to review file" }).click();
    await expect(page.getByRole("dialog", { name: "Review pi with opencode" })).toBeVisible();
  } finally {
    await app.close();
    await closeFixtureDaemon(profile);
    rmSync(root, { recursive: true, force: true });
  }
});
