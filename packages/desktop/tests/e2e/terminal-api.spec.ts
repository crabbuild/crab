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
test "$(cat marker)" = clean
test "$(echo '{"method":"receive"}' | crab agent api)" = "[]"
case "$*" in
  *"${option} ${id}"*)
    ${events("resumed")}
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
    const { cursor } = await api("events", { once: true });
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
