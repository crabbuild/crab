import { acpFixture } from "./acp-fixture";
import { expect, test } from "@playwright/test";
import { execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { desktopApp } from "./native-app";
import { call, closeFixtureDaemon, packagedExecutable } from "./packaged-app";

test("compose across repositories, launch concurrent tasks, then deliver context to just one", async () => exercise(false));

test("collect context from the palette, search, Git and terminal", async () => exercise(true));

async function exercise(surfaces: boolean) {
  test.skip(process.platform === "win32", "Uses a POSIX fixture provider");
  test.setTimeout(180000);
  const root = mkdtempSync(path.join(tmpdir(), "compose-"));
  const profile = path.join(root, "profile");
  function repository(name: string) {
    const cwd = path.join(root, name);
    mkdirSync(cwd);
    const git = (...args: string[]) => execFileSync("git", args, { cwd });
    git("init", "-q", "--initial-branch=main");
    writeFileSync(path.join(cwd, name + ".ts"), "export const " + name + (surfaces ? ": string = 42;\nexport function calculate() {\n  return 42;\n}\n" : " = 42;\n"));
    writeFileSync(path.join(cwd, name + ".test.ts"), "// test " + name + "\n");
    git("add", ".");
    git("-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false", "commit", "-qm", "base");
    if (surfaces) {
      git("-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false", "commit", "--allow-empty", "-qm", "second commit");
    }
    writeFileSync(path.join(cwd, name + ".test.ts"), "// new " + name + "\n");
    return cwd;
  }
  const secondary = repository("secondary");
  const primary = repository("primary");
  const script = path.join(root, "codex");
  const acpPath = acpFixture(root, randomUUID(), `
    execFileSync(${JSON.stringify(script)}, [prompt, JSON.stringify(calls)]);
    text("complete");
  `);
  writeFileSync(script, `#!/bin/sh
set -eu
case "$1" in
  *"Task: first"*) job=first ;;
  *"Task: second"*) job=second ;;
  *"Task: again"*) job=again ;;
  *"Task: direct"*) job=direct ;;
  *) exit 22 ;;
esac
printf '%s' "$2" > ../"$job"-arguments
file=$(printf '%s' "$1" | sed -n 's/.*attached JSON at "\\([^"]*\\)".*/\\1/p')
cat "$file" > ../"$job"-received
token=$(printf '%s' "$1" | sed -n 's/.*ack \\(context-[a-f0-9-]*\\)\\..*/\\1/p')
crab agent ack "$token"
echo "$job" > result.txt
pwd > ../"$job"-cwd
if [ "$job" != again ]; then
  while ! test -f ../read-mail; do sleep 0.1; done
  crab agent receive > ../"$job"-messages
  while ! test -f ../finish; do sleep 0.1; done
fi
`, { mode: 0o755 });
  const settings = path.join(root, "settings.json");
  writeFileSync(path.join(root, "models_cache.json"), JSON.stringify({ models: [
    { slug: "test-model", visibility: "list", supported_reasoning_levels: [{ effort: "high" }, { effort: "low" }] },
  ] }));
  const pi = path.join(root, "fixture-pi");
  writeFileSync(pi, '#!/bin/sh\n[ "$1" = "--list-models" ] || exit 22\necho "local basic 8k 1k no no"\n', { mode: 0o755 });
  writeFileSync(settings, JSON.stringify({ orchestratorAgentConfigs: {
    codex: { acpPath, binaryPath: script, env: { CODEX_HOME: root } }, "claude-code": { acpPath, binaryPath: script }, pi: { acpPath, binaryPath: pi },
  } }));
  const app = await desktopApp.launch({
    executablePath: packagedExecutable(), args: ["--user-data-dir=" + profile],
    env: { ...process.env, HOME: root, USERPROFILE: root, CRAB_DESKTOP_SETTINGS_PATH: settings,
      CRAB_PTY_MODE: "in-process", CRAB_CACHE_DIR: path.join(root, "cache") },
  });
  const page = await app.firstWindow();
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  const composer = page.locator("[data-agent-composer]");
  const task = composer.getByLabel("Agent task", { exact: true });
  const result = (name: string) => existsSync(path.join(root, name)) ? readFileSync(path.join(root, name), "utf8") : "";
  const row = (name: string) => page.locator('[role="treeitem"][data-item-path="' + name + '"]');
  const modifier = process.platform === "darwin" ? "Meta" : "Control";
  const confirm = () => page.getByRole("alertdialog").getByRole("button", { name: "Confirm" }).click();
  async function open(repo: string) {
    const handle = await call(page, "open_local", { repo_id: path.basename(repo), path: repo });
    await page.evaluate(detail => window.dispatchEvent(new CustomEvent("crab:repo-opened", { detail })), { handle, path: repo });
    await expect(row(path.basename(repo) + ".ts")).toBeVisible();
  }
  try {
    await button("Skip").click();
    await button("No thanks").click();
    await open(secondary);
    await button("Open agent composer").click();
    if (!surfaces) {
      await expect(button("Agent provider")).toBeVisible();
      await page.screenshot({ path: test.info().outputPath("new-agent.png") });
    }
    await task.fill("secondary only");
    await open(primary);
    await expect(composer).toBeHidden();
    await row("primary.ts").click();
    const editor = page.locator(".monaco-editor .view-lines");
    await expect(editor).toContainText("primary");
    await editor.click();
    await page.keyboard.press(modifier + "+a");
    await expect(button("Ask Agent")).toBeVisible();
    if (surfaces) {
      page.setDefaultTimeout(10000);
      const hide = async () => button("Hide agent composer").click();
      await page.keyboard.press(modifier + "+Shift+p");
      const palette = page.getByRole("dialog", { name: "Command palette" });
      await palette.getByRole("combobox").fill("Add to Agent Context");
      await palette.getByText("Add to Agent Context", { exact: true }).click();
      await expect(composer).toBeHidden();
      await expect(page.getByRole("region", { name: "Agent context tray" })).toContainText("1");
      await button("Expand agent composer").click();
      await expect(composer).toContainText("primary.ts · L");
      await row("primary.test.ts").dragTo(composer);
      await expect(composer).toContainText("primary.test.ts");
      writeFileSync(path.join(primary, "primary.test.ts"), "// refreshed\n");
      await button("Refresh primary.test.ts").click();
      await expect(composer.locator("pre")).toContainText("refreshed");
      await button("Remove primary.test.ts").click();
      writeFileSync(path.join(primary, "primary.test.ts"), "// new primary\n");
      await task.press("@");
      const searchContext = composer.getByLabel("Find context");
      await searchContext.press("@");
      await expect(task).toHaveValue("@");
      await task.fill("API_KEY=example-only");
      await expect(button("Review launch")).toBeDisabled();
      await composer.getByRole("checkbox", { name: /reviewed the potentially sensitive/ }).click();
      await expect(button("Review launch")).toBeEnabled();
      await task.fill("API_KEY=updated-example");
      await expect(button("Review launch")).toBeDisabled();
      await task.fill("");
      await task.press("@");
      await expect(composer.locator("#context-option-1")).toBeVisible();
      await searchContext.press("ArrowDown");
      await expect(searchContext).toHaveAttribute("aria-activedescendant", "context-option-1");
      await searchContext.press("Escape");
      await expect(searchContext).toBeHidden();
      await task.press("@");
      await button("Symbols").click();
      await searchContext.fill("calculate");
      await expect(composer.locator("#context-option-0")).toContainText("calculate");
      await searchContext.press("Enter");
      await composer.getByRole("button", { name: /^calculate ·/ }).click();
      await expect(composer.locator("pre")).toContainText("return 42;");
      await expect(composer.locator("pre")).toContainText("}");
      await button("New task").click();
      await hide();
      await row("primary.ts").click();
      await expect(page.locator(".monaco-editor .squiggly-error").first()).toBeVisible({ timeout: 15000 });
      await editor.click({ button: "right", position: { x: 10, y: 8 } });
      await page.getByRole("menuitem", { name: "Ask Agent about Diagnostics", exact: true }).click({ delay: 400 });
      await button("Diagnostics · primary.ts").click();
      await expect(composer.locator("pre")).toContainText("not assignable");
      await hide();
      await page.getByText("Search", { exact: true }).first().click();
      const search = page.getByPlaceholder("Search", { exact: true });
      await search.fill("42");
      await search.press("Enter");
      await button("Ask about results").click();
      await button("Search · 42").click();
      await expect(composer.locator("pre")).toContainText("export const primary");
      await hide();
      const navigation = page.getByRole("navigation", { name: "Primary", exact: true });
      await navigation.getByRole("button", { name: "Git", exact: true }).click();
      await button("Changes").click();
      await page.getByText("primary.test.ts", { exact: true }).first().click();
      await button("Ask about hunk").click();
      await composer.getByRole("button", { name: /^Unstaged · primary.test.ts/ }).click();
      await expect(composer.locator("pre")).toContainText("+// new primary");
      await hide();
      await button("History").click();
      await page.getByText("second commit", { exact: true }).first().click();
      await button("Add to Agent Context").first().click();
      await expect(composer).toBeHidden();
      await page.getByText("base", { exact: true }).first().click();
      await expect(page.getByText("base", { exact: true })).toHaveCount(2);
      await button("Add to Agent Context").first().click();
      await button("Expand agent composer").click();
      await expect(composer.getByRole("button", { name: /^Commit / })).toHaveCount(2);
      await hide();
      await navigation.getByRole("button", { name: "Terminal", exact: true }).click();
      const input = page.locator("textarea[aria-label='Terminal input']:visible").first();
      await input.focus();
      await page.keyboard.type("printf '\\033]133;C\\007failed-%s\\n\\033]133;D;7\\007\\033]133;A\\007' check; echo ready > ../ready; (exit 7)");
      await page.keyboard.press("Enter");
      await expect.poll(() => result("ready")).toContain("ready");
      const menu = async (name: string) => {
        await page.locator("[data-terminal]:visible canvas").first().click({ button: "right" });
        await page.getByRole("menuitem", { name }).click();
      };
      await menu("Ask about last command");
      await expect(composer).toContainText("Last command");
      await composer.getByRole("button", { name: /^Last command/ }).click();
      await expect(composer.locator("pre")).toContainText("failed-check");
      await hide();
      await menu("Select All");
      await menu("Add to Agent Context");
      await button("Expand agent composer").click();
      await button("Terminal selection").click();
      await expect(composer.locator("pre")).toContainText("failed-check");
      return;
    }
    await page.keyboard.press(modifier + "+l");
    await expect(task).toHaveValue("");
    await expect(composer).toContainText("primary.ts · L");
    await task.press("@");
    await button("Insert literal @").click();
    await expect(task).toHaveValue("@");
    await task.fill("");
    await task.fill("Keep my instructions");
    await button("Task template").click();
    await page.getByRole("menuitem", { name: "Review", exact: true }).click();
    await expect(task).toBeFocused();
    await button("Task template").click();
    await page.getByRole("menuitem", { name: "Refactor", exact: true }).click();
    await expect(task).toHaveValue(/Keep my instructions$/);
    await expect(task).not.toHaveValue(/Review these changes/);
    await expect(task).toHaveValue(/Simplify/);
    await button("New task").click();
    await expect(task).toHaveValue("");
    await expect(composer).not.toContainText("primary.ts · L");
    await button("Hide agent composer").click();
    await editor.click();
    await page.keyboard.press(modifier + "+a");
    await page.keyboard.press(modifier + "+l");
    await task.press("@");
    await expect(composer).toContainText("Suggested · primary.test.ts");
    await button("Symbols").click();
    await composer.getByRole("button", { name: /primary · primary.ts/ }).first().click();
    await button("Context").click();
    await button("Changes").last().click();
    await composer.getByRole("button", { name: /Unstaged · primary.test.ts/ }).click();
    await expect(button("Remove Unstaged · primary.test.ts")).toBeVisible();
    await button("Context").click();
    await composer.getByLabel("Source repository").selectOption("secondary");
    await composer.getByRole("button", { name: "secondary.ts", exact: true }).click();
    await expect(composer).toContainText("secondary / secondary.ts");
    await button("Context").click();
    await button("Collections").click();
    await composer.getByLabel("Collection name").fill("sample");
    await button("Save context").click();
    await button("Remove secondary.ts").click();
    await button("sample · 4").click();
    await expect(composer).toContainText("secondary / secondary.ts");
    const model = composer.getByRole("button", { name: "Model", exact: true });
    const effort = composer.getByRole("button", { name: "Effort", exact: true });
    const pick = async (control: string, name: string) => {
      await button(control).click();
      await page.getByRole("menuitemradio", { name, exact: true }).click();
    };
    await pick("Agent provider", "Codex");
    await model.click();
    await expect(page.getByRole("menuitemradio", { name: "CLI default" })).toHaveAttribute("aria-checked", "true");
    await page.getByRole("menuitemradio", { name: "test-model" }).click();
    await effort.click();
    await expect(page.getByRole("menuitemradio")).toHaveCount(3);
    await page.getByRole("menuitemradio", { name: "High" }).click();
    await pick("Agent provider", "Pi");
    await model.click();
    await page.getByRole("menuitem", { name: "Load models" }).click();
    await expect(composer.getByText("Loading models…")).toBeHidden();
    await pick("Model", "local/basic");
    await expect(effort).toBeDisabled();
    await pick("Agent provider", "Claude Code");
    await expect(model).toHaveText("");
    await expect(effort).toHaveText("");
    await pick("Model", "Opus 5.5");
    await pick("Effort", "High");
    await task.fill("Trace the request through the API and explain where it is validated.");
    await page.screenshot({ path: test.info().outputPath("claude-task.png") });
    await model.click();
    await expect(page.getByRole("menuitemradio", { name: "Opus 5.5" })).toHaveAttribute("aria-checked", "true");
    await page.screenshot({ path: test.info().outputPath("claude-models.png") });
    await page.getByRole("menuitemradio", { name: "Fable 5.2" }).click();
    await expect(effort).toHaveText("");
    await button("Review launch").click();
    const approval = page.getByRole("alertdialog");
    await expect(approval).toContainText("Claude Code (claude-fable-5-2)");
    await expect(approval.getByRole("button", { name: "Cancel" })).toBeFocused();
    const skip = approval.getByRole("checkbox", { name: /Skip confirmation/ });
    await expect(skip).not.toBeChecked();
    await page.screenshot({ path: test.info().outputPath("launch-review.png") });
    await skip.check();
    const attachment = approval.getByText("secondary / secondary.ts", { exact: true });
    await attachment.click();
    await expect(approval.getByText("export const secondary = 42;", { exact: true })).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(task).toBeFocused();
    await expect(task).toHaveValue("Trace the request through the API and explain where it is validated.");
    await expect(composer.getByRole("alert")).toHaveCount(0);
    await button("Review launch").click();
    await expect(skip).not.toBeChecked();
    await approval.getByRole("button", { name: "Cancel" }).click();
    await expect(task).toBeFocused();
    await expect(composer.getByRole("alert")).toHaveCount(0);
    await model.click();
    await page.getByRole("menuitem", { name: "Provider aliases" }).press("ArrowRight");
    await page.getByRole("menuitemradio", { name: "opus", exact: true }).click();
    await expect(model).toHaveText("opus");
    await pick("Effort", "Max");
    await task.fill("first");
    await pick("Model", "Custom…");
    await composer.getByLabel("Custom model").fill("--invalid");
    await expect(button("Review launch")).toBeDisabled();
    await pick("Agent provider", "Codex");
    await expect(model).toHaveText("test-model");
    await expect(effort).toHaveText("High");
    await composer.getByRole("button", { name: "Run options" }).click();
    await composer.getByLabel("Run name").fill("audit");
    await button("Parallel task").click();
    await composer.getByLabel("Parallel task 2").fill("second");
    await page.screenshot({ path: test.info().outputPath("composer.png") });
    await button("Review launches").click();
    await expect(page.getByRole("alertdialog")).toContainText("audit-1");
    await expect(page.getByRole("alertdialog")).toContainText("test-model · high effort");
    await confirm();
    await expect(page.getByRole("alertdialog")).toContainText("audit-2");
    await skip.check();
    await confirm();
    for (const name of ["first","second"]) {
      await expect.poll(() => result(name + "-received"), { timeout: 30000 }).toContain("new primary");
      expect(result(name + "-received")).toContain("export const secondary");
      expect(JSON.parse(result(name + "-arguments"))).toMatchObject([
        { method: "initialize" }, { method: "session/new" },
        { method: "session/set_config_option", params: { configId: "model", value: "test-model" } },
        { method: "session/set_config_option", params: { configId: "thought_level", value: "high" } },
        { method: "session/prompt" },
      ]);
      expect(result(name + "-arguments")).not.toContain("export const secondary");
      await expect.poll(() => result(name + "-cwd")).toContain("primary-crab-audit");
    }
    expect(result("first-received")).toBe(result("second-received"));
    expect(result("first-cwd")).not.toBe(result("second-cwd"));
    await button("Compare tasks").click();
    const comparison = page.getByRole("dialog", { name: "Compare parallel tasks" });
    await expect(comparison).toContainText("audit-1");
    await expect(comparison).toContainText("audit-2");
    await expect(comparison.getByText("Working · result.txt")).toHaveCount(2, { timeout: 15000 });
    await page.keyboard.press("Escape");
    await button("Open agent composer").click();
    await expect(composer).toContainText("Context read", { timeout: 10000 });
    const target = composer.getByLabel("Agent session");
    const first = await target.locator("option").filter({ hasText: "audit-1" }).getAttribute("value");
    await target.selectOption(first!);
    await expect(model).toBeHidden();
    await expect(composer).toContainText("test-model · high effort");
    await expect(composer).toContainText("result.txt", { timeout: 15000 });
    await task.fill("hello first");
    await composer.getByRole("button", { name: "Review message" }).click();
    await confirm();
    await expect(composer).toContainText("Last message · Queued");
    writeFileSync(path.join(root, "read-mail"), "");
    await expect.poll(() => result("first-messages")).toContain("hello first");
    await expect.poll(() => result("second-messages")).toBeTruthy();
    expect(result("second-messages")).not.toContain("hello first");
    await expect(composer).toContainText("Last message · Retrieved", { timeout: 12000 });
    writeFileSync(path.join(root, "finish"), "");
    await expect(composer.getByRole("button", { name: "Send follow-up" })).toBeVisible({ timeout: 15000 });
    await composer.getByRole("button", { name: "Run options" }).click();
    const preference = composer.getByRole("checkbox", { name: /Skip confirmation/ });
    await expect(preference).toBeChecked();
    await preference.click();
    await expect(composer.getByRole("button", { name: "Review follow-up" })).toBeVisible();
    await preference.click();
    await composer.getByRole("button", { name: "Run options" }).click();
    await expect(composer).toContainText("Run completed", { timeout: 12000 });
    await button("Compare tasks").click();
    await expect(comparison.getByText("complete", { exact: true })).toHaveCount(2);
    await page.keyboard.press("Escape");
    await button("Context").click();
    await button("Collections").click();
    await button("sample · 4").click();
    await task.fill("again");
    await task.press("Shift+Enter");
    await expect(task).toHaveValue("again\n");
    await task.press("Enter");
    await expect(approval).toBeHidden();
    await expect.poll(() => result("again-received"), { timeout: 15000 }).toBe(result("first-received"));
    expect(JSON.parse(result("again-arguments"))).toMatchObject([
      { method: "initialize" }, { method: "session/new" },
      { method: "session/set_config_option", params: { configId: "model", value: "test-model" } },
      { method: "session/set_config_option", params: { configId: "thought_level", value: "high" } },
      { method: "session/prompt", params: { prompt: [{ text: expect.stringContaining("Task: first") }] } },
      { method: "session/prompt", params: { prompt: [{ text: expect.stringContaining("Task: again") }] } },
    ]);
    await expect.poll(() => result("again-cwd")).toBe(result("first-cwd"));
    const chat = page.getByRole("region", { name: "Agent conversation" });
    await expect(chat.getByText("first", { exact: true })).toBeVisible();
    await expect(chat.getByText("hello first", { exact: true })).toBeVisible();
    await expect(chat.getByText("again", { exact: true })).toBeVisible();
    await expect(chat.getByText("complete", { exact: true })).toHaveCount(2);
    await expect(chat.getByText("second", { exact: true })).toHaveCount(0);
    await page.screenshot({ path: test.info().outputPath("chat-follow-up.png") });
    await button("Open agent composer").click();
    await expect(button("Launch")).toBeVisible();
    await pick("Agent provider", "Claude Code");
    await expect(button("Review launch")).toBeVisible();
    await pick("Agent provider", "Codex");
    await button("Context").click();
    await button("Collections").click();
    await button("sample · 4").click();
    await task.fill("direct");
    await button("Launch").click();
    await expect.poll(() => result("direct-received"), { timeout: 15000 }).toBe(result("first-received"));
    await expect(chat.getByText("direct", { exact: true })).toBeVisible();
    await expect(approval).toBeHidden();
    await page.getByText("secondary", { exact: true }).first().click();
    await expect(task).toHaveValue("secondary only");
  } finally {
    writeFileSync(path.join(root, "finish"), "");
    writeFileSync(path.join(root, "read-mail"), "");
    if (!page.isClosed()) await page.screenshot({ path: test.info().outputPath("final.png") });
    await app.close();
    await closeFixtureDaemon(profile);
    rmSync(root, { recursive: true, force: true });
  }
}
