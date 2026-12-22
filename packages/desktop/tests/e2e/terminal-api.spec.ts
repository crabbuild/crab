import { expect, test } from "@playwright/test";
import { execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { desktopApp } from "./native-app";
import { call, closeFixtureDaemon, packagedExecutable } from "./packaged-app";

test("terminal API launches isolated providers and resumes only the recorded conversation", () => terminalApi());
test("agent review follows working and committed versions of the same file", () => terminalApi(true));

async function terminalApi(reviewOnly = false) {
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
  if (reviewOnly) {
    mkdirSync(path.join(repo, "src"));
    writeFileSync(path.join(repo, "src/tracking.ts"), "export function storageFor(path: string) {\n  return 'git';\n}\n");
  }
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
if test "$#" -eq 0 || test "$#" -eq 2 && test -t 0; then
  pwd > ../native-dir
  echo "$*" > ../native-args
  read -r line
  echo "$line" > ../native-input
  exit
fi
test "$(echo '{"method":"receive"}' | crab agent api)" = "[]"
case "$*" in
  *"${option} ${id}"*)
    ${events("resumed")}
    ;;
  *"Inspect the storage rules"*) ${events("All files currently use Git storage.")} ;;
  *"Route model weights"*)
    mkdir -p docs
    echo 'Track model weights with Xet.' > docs/storage.md
    cat > src/tracking.ts <<'END'
export function storageFor(path: string) {
  if (path.endsWith(".safetensors")) return "xet";
  return "git";
}
END
    git add docs src
    git -c user.name=Fixture -c user.email=test@example.invalid -c commit.gpgsign=false commit -qm "Route model weights to Xet"
    cat > src/tracking.ts <<'END'
const modelExtensions = [".safetensors", ".onnx"];

export function storageFor(path: string) {
  const name = path.toLowerCase();
  if (modelExtensions.some(ext => name.endsWith(ext))) {
    return "xet";
  }

  return "git";
}
END
    ${events("Committed Xet tracking for model weights. Added local ONNX support for review.")}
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
        if (reviewOnly && await dialog.isVisible()) {
          await expect(dialog).toContainText("New pointer-only worktree");
          await dialog.screenshot({ path: test.info().outputPath("launch.png") });
        }
        if (await dialog.isVisible()) await dialog.getByRole("button", { name: "Confirm" }).click();
      }
      await expect.poll(() => existsSync(file), { timeout: 30000 }).toBe(true);
      return JSON.parse(readFileSync(file, "utf8"));
    }
    if (reviewOnly) {
      const launch = async (name: string, task: string) => {
        const { runId } = await api("run", { name, task, agent: "opencode" }, true);
        // Leave the report unread so the task summary can show it.
        await expect(page.locator("[data-tab-id]").filter({ hasText: name }).locator('[data-program-state="done"]')).toBeVisible();
        expect(await api("review", { target: runId })).toMatchObject({ opened: runId });
        return page.getByRole("dialog", { name: new RegExp(name) });
      };
      const clean = await launch("audit", "Inspect the storage rules");
      await expect(clean).toContainText("No file changes");
      await expect(clean.getByRole("complementary")).toHaveCount(0);
      await expect(clean).toContainText("All files currently use Git storage.");
      await expect.poll(async () => (await clean.boundingBox())?.width).toBeLessThan(800);
      await page.screenshot({ path: test.info().outputPath("clean.png") });
      await page.keyboard.press("Escape");
      const review = await launch("models", "Route model weights to Xet and update the storage guide");
      const patch = review.locator("diffs-container");
      await expect(patch).toContainText("modelExtensions");
      const files = review.getByRole("complementary", { name: "Changed files" });
      await expect(files.getByRole("button", { name: "src/tracking.ts" })).toHaveCount(2);
      await page.screenshot({ path: test.info().outputPath("changes.png") });
      await files.getByRole("button", { name: "Mark viewed" }).click();
      await expect(files.getByRole("button", { name: "Mark unseen" })).toBeVisible();
      const filter = files.getByRole("searchbox");
      await filter.fill("tracking");
      await files.getByRole("button", { name: "Next file" }).click();
      await expect(patch).toContainText("safetensors");
      await expect(patch).not.toContainText("modelExtensions");
      await expect(files.getByRole("button", { name: "Mark viewed" })).toBeVisible();
      await files.getByRole("button", { name: "Show split diff" }).click();
      await expect(files.getByRole("button", { name: "Show unified diff" })).toBeVisible();
      await expect(patch).toContainText("safetensors");
      await page.screenshot({ path: test.info().outputPath("split.png") });
      await review.getByRole("tab", { name: "Summary" }).click();
      await expect(review).toContainText("Route model weights to Xet");
      await page.screenshot({ path: test.info().outputPath("summary.png") });
      await review.getByRole("button", { name: "Back to terminal" }).click();
      await expect(review).toHaveCount(0);
      await page.getByRole("navigation", { name: "Agent task" }).getByRole("button", { name: "Changes" }).click();
      const inline = page.getByRole("region", { name: "Agent diff" });
      await expect(review).toHaveCount(0);
      await expect(inline.locator("diffs-container")).toContainText("modelExtensions");
      await inline.getByRole("button", { name: "Follow up" }).click();
      await expect(inline).toBeVisible();
      const composer = page.locator("[data-agent-composer]");
      await expect(composer.getByLabel("Agent session").locator("option:checked")).toContainText("models");
      await composer.getByRole("button", { name: /tracking\.ts/ }).first().click();
      await expect(composer.locator("pre")).toContainText("modelExtensions");
      return;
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
    const tabs = page.locator("[data-tab-id][data-session-type]");
    const names = { antigravity: "Antigravity", opencode: "OpenCode", pi: "Pi" };
    const proof = (file: string) => path.join(root, "native-" + file);
    async function nativeSession(name: string, agent: keyof typeof sessions, cwd: string, change = false) {
      for (const file of ["dir", "args", "input"]) rmSync(proof(file), { force: true });
      await tabs.filter({ hasText: name }).last().click();
      const header = page.getByRole("navigation", { name: "Agent task" });
      if (change) {
        const list = await page.evaluate(() => window.crab.termAgentList());
        const changeAvailability = async (...enabled: string[]) => {
          const configs = list.map(({ type }) => [type, { ...orchestratorAgentConfigs[type], enabled: enabled.includes(type) }]);
          writeFileSync(settings, JSON.stringify({ orchestratorAgentConfigs: Object.fromEntries(configs) }));
          await page.evaluate(() => window.dispatchEvent(new Event("focus")));
        };
        const choose = header.getByRole("button", { name: "Open " + name + " with another agent" });
        await expect(choose).toBeVisible();
        await changeAvailability(name);
        await expect(choose).toBeHidden();
        await expect(header.getByRole("button", { name: "Resume in OpenCode" })).toBeVisible();
        await changeAvailability();
        await expect(header.getByRole("button", { name: /No agents available/ })).toBeVisible();
        await changeAvailability(agent);
        await expect(choose).toHaveText("Open in");
        await expect(header.getByRole("button", { name: /Resume in/ })).toHaveCount(0);
        await choose.click();
        await expect(page.getByRole("menuitem")).toHaveCount(1);
        await page.getByRole("menuitem", { name: names[agent], exact: true }).click();
        writeFileSync(settings, JSON.stringify({ orchestratorAgentConfigs }));
      } else {
        await header.getByRole("button", { name: "Resume in " + names[agent] }).click();
      }
      const native = tabs.filter({ hasText: names[agent] + " · " + name });
      await expect(native).toHaveCount(1);
      await expect.poll(() => existsSync(proof("args"))).toBe(true);
      expect(readFileSync(proof("dir"), "utf8").trim()).toBe(cwd);
      const flag = agent === "antigravity" ? "--conversation" : "--session";
      expect(readFileSync(proof("args"), "utf8").trim()).toBe(change ? "" : flag + " " + sessions[agent]);
      await header.getByRole("button", { name, exact: true }).click();
      await header.getByRole("button", { name: "Show " + names[agent] }).click();
      await expect(native).toHaveCount(1);
      await terminal.focus();
      await page.keyboard.type("continue here");
      await page.keyboard.press("Enter");
      await expect.poll(() => existsSync(proof("input")) && readFileSync(proof("input"), "utf8").trim()).toBe("continue here");
      await native.hover();
      await native.getByRole("button", { name: "Close terminal" }).click();
      const confirmClose = page.getByRole("alertdialog").filter({ hasText: "A command is still running" });
      await expect.poll(async () => !await native.count() || await confirmClose.isVisible()).toBe(true);
      if (await confirmClose.isVisible()) await confirmClose.getByRole("button", { name: "Confirm" }).click();
      await expect(native).toHaveCount(0);
      await tabs.filter({ hasText: name }).last().click();
      await header.getByRole("button", { name: "Back to parent terminal" }).click();
      await expect(header).toBeHidden();
    }
    for (const agent of agents) {
      const job = await api("run", { name: agent, agent, task: "first task", durable: agent === "opencode" }, true);
      expect(job).toMatchObject({ agent, name: agent, state: "running", branch: expect.stringMatching("^" + agent + "/") });
      const target = job.runId;
      expect(await api("wait", { target })).toMatchObject({ text: "first" });
      expect(await api("status", { target })).toMatchObject({ session: sessions[agent], exitCode: 0 });
      expect(await api("changes", { target })).toMatchObject({ untracked: [{ path: "change" }] });
      await nativeSession(agent, agent, job.cwd);
      if (agent === "opencode") await nativeSession(agent, "pi", job.cwd, true);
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
}
