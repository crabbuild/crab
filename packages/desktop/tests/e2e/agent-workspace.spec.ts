import { acpFixture } from "./acp-fixture";
import { test, expect } from "@playwright/test";
import { execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync, mkdtempSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import path from "node:path";
import { desktopApp } from "./native-app";
import { call, closeFixtureDaemon, packagedExecutable } from "./packaged-app";

test("editor and managed agent share a terminal with live isolated changes", () => agentWorkspace(false));
test("first launch from Explorer shows chat before the checkout finishes", () => agentWorkspace(true));

async function agentWorkspace(cold: boolean) {
  test.skip(process.platform === "win32", "Requires a POSIX shell");
  const live = process.env.CRAB_LIVE_CODEX === "1";
  test.setTimeout(live ? 300_000 : 120_000);
  const root = mkdtempSync(path.join(tmpdir(), "crab-panel-"));
  const repo = path.join(root, "project");
  const home = path.join(root, "home");
  const settings = path.join(root, "settings.json");
  const word = randomUUID().slice(0, 8);
  mkdirSync(path.join(repo, "src"), { recursive: true });
  mkdirSync(home);
  const git = (...args: string[]) => execFileSync("git", args, { cwd: repo, encoding: "utf8" }).trim();
  git("init", "--initial-branch=main");
  writeFileSync(path.join(repo, "src/note.txt"), "original\n");
  writeFileSync(path.join(repo, "local.txt"), "clean");
  git("add", ".");
  git("-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false", "commit", "-m", "Initial");
  writeFileSync(path.join(repo, "local.txt"), "dirty");

  const session = randomUUID();
  const fixture = acpFixture(root, session, `
    if (resumed || calls.filter(c => c.method === "session/prompt").length > 1) {
      writeFileSync(${JSON.stringify(path.join(root, "resumed-args"))}, JSON.stringify(calls));
      text("Resumed with context");
      if (prompt === "Queue this task") return;
    } else {
      update({ sessionUpdate: "tool_call", toolCallId: "call", title: "Read src/note.txt", kind: "read",
        locations: [{ path: "src/note.txt", line: 1 }], status: "in_progress" });
      if (${cold}) {
        if (await requestPermission() !== "once") process.exit(5);
        send({ method: "elicitation/create", id: "question", params: {
          sessionId, mode: "form", message: "Which target?", requestedSchema: { type: "object", required: ["target"],
            properties: { target: { title: "Target", type: "string", enum: ["Development", "Staging"] } } }
        } });
        const response = await new Promise(done => { permission = done; });
        if (response.action !== "accept" || response.content.target !== "Development") process.exit(6);
        update({ sessionUpdate: "subagent_update", sessionId: "child", title: "Inspect files", state: { state: "running" } });
        update({ sessionUpdate: "subagent_update", sessionId: "child", state: { state: "idle" } });
        update({ sessionUpdate: "available_commands_update", availableCommands: [{ name: "compact", description: "Compact context" }] });
      }
      update({ sessionUpdate: "tool_call_update", toolCallId: "call", title: "cat src/note.txt", status: "completed",
        locations: [{ path: "src/note.txt", line: 1 }], rawOutput: "internal command output" });
      update({ sessionUpdate: "notice", severity: "info", title: "Ready to inspect" });
      update({ sessionUpdate: "plan_update", plan: { type: "markdown", planId: "read", content: "Check snapshots" } });
      update({ sessionUpdate: "usage_update", used: 24, size: 500 });
      update({ sessionUpdate: "agent_message_chunk", content: { type: "resource_link", name: "Reference file", uri: "file:///note" } });
      text("Checking **the ");
      text("reference** before updating both files.");
      writeFileSync("src/note.txt", "${word}\\n");
      writeFileSync("new.txt", "${word}\\n");
      if (!${cold}) {
        const tool = (kind, title, status = "completed", content = []) =>
          update({ sessionUpdate: "tool_call", toolCallId: kind, kind, title, status, content });
        const output = text => ({ type: "content", content: { type: "text", text } });
        update({ sessionUpdate: "tool_call", toolCallId: "ls", kind: "execute", title: "List files", status: "completed" });
        update({ sessionUpdate: "tool_call", toolCallId: "pwd", kind: "execute", title: "Show directory", status: "completed" });
        tool("search", "Find references");
        tool("fetch", "Fetch docs");
        tool("read", "Read reference");
        tool("execute", "Check snapshot", "failed", [output("Check failed"), { type: "terminal", terminalId: "check-log" },
          { type: "content", content: { type: "resource_link", name: "Check details", uri: "file:///check" } }]);
        tool("edit", "Update note", "completed", [{ type: "diff", path: "src/note.txt", oldText: "original", newText: "${word}" }]);
        for (const kind of ["move", "delete", "think", "switch_mode"]) tool(kind, "Example " + kind);
        tool("other", "Waiting for index", "in_progress");
      }
      if (${cold}) {
        while (!require("node:fs").existsSync(${JSON.stringify(path.join(root, "next-prompt"))})) await new Promise(done => setTimeout(done, 50));
      } else execFileSync("sleep", ["6"]);
      text("\\n\\nUpdated **both files** with ${word}.\\n\\n- [src/note.txt](/src/note.txt)\\n- [new.txt](/new.txt)");
    }
  `);
  const native = path.join(root, "fixture-codex");
  writeFileSync(native, "#!/bin/sh\necho native > new.txt\nsleep 6\n", { mode: 0o755 });
  const codex = live ? { binaryPath: execFileSync("which", ["codex"], { encoding: "utf8" }).trim(),
    env: { HOME: homedir() }, acpPath: execFileSync("which", ["codex-acp"], { encoding: "utf8" }).trim() } : { binaryPath: native, acpPath: fixture };
  writeFileSync(settings, JSON.stringify({ orchestratorAgentConfigs: { codex } }));
  const env = Object.fromEntries(Object.entries(process.env).filter(([k]) => !k.startsWith("CODEX_") || k === "CODEX_HOME"));
  const profile = path.join(root, "profile");
  // Disposable HOME has no OS keychain. Opt in only on a host with an unlocked keyring.
  const keyring = !live && !cold && process.env.CRAB_TEST_KEYRING === "1";
  const app = await desktopApp.launch({
    executablePath: packagedExecutable(), args: ["--user-data-dir=" + profile],
    env: { ...env, HOME: home, USERPROFILE: home, CRAB_DESKTOP_SETTINGS_PATH: settings, CRAB_PTY_MODE: "in-process", CRAB_CACHE_DIR: path.join(root, "cache") },
  });
  const page = await app.firstWindow();
  page.setDefaultTimeout(15000);
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  const row = (file: string) => page.locator('[role="treeitem"][data-item-path="' + file + '"]');
  try {
    await button("Skip").click();
    await button("No thanks").click();
    if (cold && !live) {
      await page.emulateMedia({ reducedMotion: "reduce" });
      await page.evaluate(() => {
        const key = "crab.settings.v1";
        localStorage.setItem(key, JSON.stringify({ ...JSON.parse(localStorage.getItem(key) || "{}"), theme: "light" }));
      });
      await page.reload();
      await expect(page.locator("html")).toHaveClass(/theme-light/);
    }
    const handle = await call(page, "open_local", { repo_id: "panel", path: repo });
    await page.evaluate(detail => window.dispatchEvent(new CustomEvent("crab:repo-opened", { detail })), { handle, path: repo });
    if (cold) {
      await row("src/").click();
      await row("src/note.txt").click();
      await expect(page.locator(".monaco-editor .view-lines")).toContainText("original");
      await row("src/note.txt").click({ button: "right" });
      await button("Ask Agent").click();
      const composer = page.locator("[data-agent-composer]");
      await button("Agent provider").click();
      await page.getByRole("menuitemradio", { name: "Codex", exact: true }).click();
      if (live && process.env.CRAB_TEST_CODEX_MODEL) {
        await button("Model").click();
        await page.getByRole("menuitemradio", { name: "Custom…" }).click();
        await composer.getByLabel("Custom model").fill(process.env.CRAB_TEST_CODEX_MODEL);
      }
      await button("Run options").click();
      await composer.getByRole("checkbox", { name: /Skip confirmation/ }).check();
      const instruction = "Read the attached src/note.txt snapshot and reply with its single word. Do not edit files.";
      await composer.getByLabel("Agent task").fill(instruction);
      // Hold a real checkout so the intermediate view and its controls are
      // observable independently of machine speed.
      const release = path.join(root, "release-checkout");
      writeFileSync(path.join(repo, ".git/hooks/post-checkout"), `#!/bin/sh
for i in $(seq 1 200); do
  test -f "${release}" && exit 0
  sleep 0.1
done
exit 1
`, { mode: 0o755 });
      await button("Launch").click();
      const chat = page.getByRole("region", { name: "Agent conversation" });
      await expect(chat.getByLabel("You")).toHaveText(instruction);
      await expect(chat.getByRole("status")).toHaveText("Creating isolated worktree…");
      await expect(button("Cancel launch")).toBeEnabled();
      await expect(composer).toBeHidden();
      await expect(page.locator("[data-terminal]")).toHaveCount(0);
      await page.screenshot({ path: test.info().outputPath("launching.png") });
      writeFileSync(release, "");
      await expect(chat.getByLabel("Agent reply").or(chat.getByRole("group", { name: "Tool permission" }))).toBeVisible({ timeout: 30000 });
      await expect(chat.getByLabel("You")).toHaveCount(1);
      if (!live) {
        const permission = chat.getByRole("group", { name: "Tool permission" });
        await expect(permission).toContainText("Read src/note.txt");
        await expect(permission.getByText("src/note.txt:1")).toBeInViewport();
        await expect(chat.getByRole("status")).toHaveText("Waiting for permission");
        await expect(permission.getByRole("button", { name: "Allow Persistent" })).toBeVisible();
        await page.screenshot({ path: test.info().outputPath("permission.png") });
        await permission.getByRole("button", { name: "Allow once" }).click();
        await expect(permission).toBeHidden();
        const form = chat.getByRole("form", { name: "Agent question" });
        await expect(form).toContainText("Which target?");
        await form.getByLabel("Target").selectOption("Development");
        await form.getByRole("button", { name: "Send answers" }).click();
        await expect(form).toBeHidden();
        await expect(chat.getByLabel("Agent reply")).toBeVisible();
      }
      // Adapter commands can contain the same words in their descriptions.
      const response = live ? chat.getByRole("paragraph").filter({ hasText: /^original$/i }) : chat.getByText("the reference", { exact: true });
      await expect(response).toBeVisible({ timeout: live ? 90000 : 15000 });
      await expect(page.locator("[data-terminal]")).toHaveCount(0);
      if (!live) {
        await expect(chat.getByRole("note")).toContainText("Ready to inspect");
        await expect(chat.getByText("Check snapshots")).toBeVisible();
        const details = chat.getByRole("button", { name: "Session details" });
        await details.focus();
        await details.press("Enter");
        const popover = page.getByRole("dialog", { name: "Session details" });
        await expect(popover).toContainText("24 / 500 context tokens");
        await expect(popover).toContainText("Inspect files");
        await expect(popover).toContainText("idle");
        await page.screenshot({ path: test.info().outputPath("session.png") });
        await page.keyboard.press("Escape");
        await expect(popover).toBeHidden();
        await expect(details).toBeFocused();
        const plan = chat.locator("summary").filter({ hasText: "Plan" });
        await expect(plan).toHaveCSS("transition-duration", "0s");
        await expect(chat).toHaveAttribute("data-acp-theme", "light");
        await plan.press("Space");
        await expect(chat.getByText("Check snapshots")).toBeHidden();
        await plan.press("Enter");
        await expect(chat.getByText("Check snapshots")).toBeVisible();
        await expect(chat.getByText(/Reference file/)).toBeVisible();
      }
      await page.screenshot({ path: test.info().outputPath("running.png") });
      await button("Terminal output").click();
      await expect(page.locator("[data-terminal] canvas").first()).toBeVisible();
      await button("Show chat").click();
      await expect(chat.getByLabel("Agent reply")).toBeVisible();
      if (!live) {
        await expect(chat.getByLabel("Message delivery")).toHaveValue("queue");
        const controls = chat.getByRole("group", { name: "Chat reply" });
        await expect(controls.getByRole("button", { name: "Stop agent" })).toBeInViewport();
        await chat.getByLabel("Agent reply").fill("Queue this task");
        await chat.getByRole("button", { name: "Review message" }).click();
        const confirm = page.getByRole("alertdialog");
        await expect(confirm).toContainText("Queue after the current turn");
        await confirm.getByRole("button", { name: "Confirm" }).click();
        await expect(chat.getByText("Queued", { exact: true })).toBeVisible();
        writeFileSync(path.join(root, "next-prompt"), "");
        await expect(chat).toContainText("Resumed with context");
        await button("Stop agent").click();
        await expect(chat).toContainText("Exited with code 130");
        await expect(chat.getByText("Sent", { exact: true })).toBeVisible();
        rmSync(release);
        await button("New Agent").click();
        const draft = composer.getByLabel("Agent task");
        await draft.fill("Do not spawn this task");
        await button("Launch").click();
        await expect(chat.getByRole("status")).toHaveText("Creating isolated worktree…");
        await button("Cancel launch").click();
        await expect(chat.getByRole("status")).toHaveText("Cancelling launch…");
        writeFileSync(release, "");
        await expect(draft).toHaveValue("Do not spawn this task");
        await expect(draft).toBeFocused();
        await expect(composer.getByRole("alert")).toHaveText(/^Launch cancelled\. Worktree retained at /);
      }
      return;
    }
    await row("src/").click({ button: "right" });
    await button("Open Terminal Here").click();
    const panel = page.getByRole("region", { name: "Terminal page" });
    const terminal = panel.locator("textarea[aria-label='Terminal input']:visible").first();
    const proof = path.join(root, "proof");
    async function shell() {
      await terminal.focus();
      await page.keyboard.type('echo "$$ $PWD" >> "' + proof + '"');
      await page.keyboard.press("Enter");
    }
    await shell();
    await expect.poll(() => existsSync(proof) && readFileSync(proof, "utf8")).toContain(repo + "/src");
    await expect(button("New Agent")).toBeVisible();
    await button("Agent runs").click();
    await expect(page.getByText(/No managed runs yet/)).toBeVisible();
    await page.keyboard.press("Escape");
    const separator = page.getByRole("separator", { name: "Resize terminal panel" });
    const height = (await panel.boundingBox())!.height;
    await separator.press("ArrowUp");
    expect((await panel.boundingBox())!.height).toBeGreaterThan(height);
    await button("Maximize terminal panel").click();
    await button("Restore terminal panel").click();
    await row("src/").click();
    await row("src/note.txt").click();
    const editor = page.locator(".monaco-editor .view-lines");
    await expect(editor).toContainText("original");
    // Small drags must follow the pointer even when grabbing off center.
    const grip = (await separator.boundingBox())!;
    const x = Math.round(grip.x + grip.width / 2);
    const y = Math.round(grip.y + 1);
    const initialPanelHeight = (await panel.boundingBox())!.height;
    const viewport = panel.locator("[data-terminal]:visible").first();
    const canvas = viewport.locator("canvas").first();
    const initialCanvasHeight = (await canvas.boundingBox())!.height;
    await page.mouse.move(x, y);
    await page.mouse.down();
    await page.mouse.move(x, y - 2);
    await expect.poll(async () => (await panel.boundingBox())!.height).toBeCloseTo(initialPanelHeight + 2, 0);
    await page.mouse.move(x, y - 120);
    await expect.poll(async () => (await canvas.boundingBox())!.height).toBeGreaterThan(initialCanvasHeight);
    await page.mouse.move(x, y);
    await page.mouse.up();
    await expect.poll(async () => (await canvas.boundingBox())!.height).toBe(initialCanvasHeight);
    expect((await panel.boundingBox())!.height).toBe(initialPanelHeight);
    const id = await viewport.getAttribute("data-terminal");
    await page.keyboard.press("Control+Backquote");
    await expect(panel).toBeHidden();
    // A hidden dock must keep processing output, including the last log
    // burst. Reopening it must expose that scrollback without a new shell.
    await page.evaluate(id => window.crab.termWrite(id!, "n=0; while [ $n -lt 150 ]; do n=$((n+1)); echo line-$n; done\r"), id);
    await expect.poll(() => page.evaluate(async id => (await window.crab.termLogRead(id!)).content, id)).toContain("line-150");
    await page.keyboard.press("Control+Backquote");
    const lock = button("Scroll lock");
    await lock.click();
    await expect(lock).toHaveAttribute("aria-pressed", "true");
    await canvas.hover();
    await page.mouse.wheel(0, -600);
    const latest = button("Jump to latest");
    await expect(latest).toBeVisible();
    await terminal.press("Space");
    await terminal.press("Backspace");
    await expect(latest).toBeVisible();
    await latest.click();
    await expect(terminal).toBeFocused();
    await expect(latest).toBeHidden();
    await lock.click();
    await shell();
    await expect.poll(() => readFileSync(proof, "utf8").trim().split("\n")).toHaveLength(2);
    expect(new Set(readFileSync(proof, "utf8").trim().split("\n")).size).toBe(1);
    await button("Hide terminal panel").click();
    await expect(editor).toBeVisible();
    await button("Toggle terminal panel").click();
    await expect(terminal).toBeVisible();
    await row("src/note.txt").click({ button: "right" });
    await button("Ask Agent").click();
    const draft = page.getByRole("dialog", { name: "Ask Agent" });
    await expect(draft).toHaveAttribute("aria-modal", "false");
    await expect(draft).toContainText("src/note.txt");
    await draft.getByRole("button", { name: "src/note.txt", exact: true }).click();
    await expect(draft).toContainText("original");
    await page.keyboard.press("Escape");
    await button("Open agent composer").click();
    await expect(draft).toContainText("src/note.txt");
    await draft.getByRole("button", { name: /^Remove / }).first().click();
    await expect(draft).toBeHidden();
    await page.keyboard.press("Escape");
    await button("New Agent").click();
    await expect(page.getByRole("dialog", { name: "New Agent" })).toBeVisible();
    await page.keyboard.press("Escape");
    await editor.click();
    await page.keyboard.press(process.platform === "darwin" ? "Meta+A" : "Control+A");
    await editor.click({ button: "right", position: { x: 10, y: 8 } });
    // Monaco delays activating the mouseup handler to avoid accidental clicks.
    await page.getByRole("menuitem", { name: "Ask Agent", exact: true }).click({ delay: 400 });
    const dialog = page.getByRole("dialog", { name: "Ask Agent" });
    await dialog.getByRole("button", { name: /^src\/note.txt · L/ }).click();
    await expect(dialog).toContainText("original");
    // The proof only exists in a dropped snapshot, beyond the task limit.
    const extra = "reference ".repeat(85) + "proof=" + word;
    await dialog.evaluate((el, text) => {
      const dataTransfer = new DataTransfer();
      dataTransfer.items.add(new File([text], "reference.txt", { type: "text/plain" }));
      el.dispatchEvent(new DragEvent("drop", { bubbles: true, dataTransfer }));
    }, extra);
    await expect(dialog).toContainText("reference.txt");
    await button("Agent provider").click();
    await page.getByRole("menuitemradio", { name: "Codex", exact: true }).click();
    const model = live && process.env.CRAB_TEST_CODEX_MODEL;
    if (model) {
      await button("Model").click();
      await page.getByRole("menuitemradio", { name: "Custom…" }).click();
      await dialog.getByLabel("Custom model").fill(model);
      await button("Effort").click();
      await page.getByRole("menuitemradio", { name: "Low", exact: true }).click();
    }
    await dialog.getByRole("button", { name: "Run options" }).click();
    await dialog.getByLabel("Run name").fill("demo");
    await dialog.getByLabel("Agent task").fill("Read the attached reference.txt snapshot. Replace the contents of src/note.txt and create new.txt in the repo root, both containing just the eight characters following proof= in that snapshot." +
      " Include one trailing newline. Then run sleep 10 to allow live review before reporting success. Do not commit.");
    await button("Review launch").click();
    const approval = page.getByRole("alertdialog");
    await expect(approval).toContainText("original");
    await expect(approval).toContainText(extra);
    if (model) await expect(approval).toContainText(model + " · low effort");
    if (live) await approval.getByRole("checkbox", { name: /Skip confirmation/ }).check();
    await approval.getByRole("button", { name: "Confirm" }).click();
    const aside = page.getByRole("complementary", { name: "Agent changes" });
    await expect(aside).toBeVisible({ timeout: 30000 });
    await expect(aside).toContainText("new.txt", { timeout: live ? 150000 : 20000 });
    const task = page.locator("[data-tab-id]").filter({ hasText: "demo" });
    await expect(task.locator("[data-program-state]")).toHaveText("Working");
    const chat = page.getByRole("region", { name: "Agent conversation" });
    await expect(chat).toContainText("Read the attached reference.txt snapshot");
    const reply = chat.getByRole("textbox", { name: "Agent reply" });
    await expect(reply).toBeVisible();
    await expect(chat.getByRole("button", { name: "Model" })).toHaveCount(0);
    if (!live) {
      await expect(chat.getByText("the reference", { exact: true })).toBeVisible();
      await chat.getByRole("button", { name: "cat src/note.txt" }).click();
      await expect(chat).toContainText("note.txt:1");
      await expect(chat.getByText("cat src/note.txt")).toBeVisible();
      await expect(chat).not.toContainText("internal command output");
      await expect(chat.getByRole("group", { name: "Waiting for index · Running" })).toBeVisible();
      await page.screenshot({ path: test.info().outputPath("chat-working.png") });
    }
    await expect(aside).not.toContainText("local.txt");
    await aside.getByRole("button", { name: "Review", exact: true }).click();
    const diff = page.getByRole("region", { name: "Agent diff" });
    await expect(diff).toBeVisible();
    await expect(chat).toBeVisible();
    await expect(page.getByRole("dialog")).toHaveCount(0);
    await aside.getByRole("button", { name: /src\/note.txt/ }).click();
    await expect(diff.locator("diffs-container")).toContainText("original");
    await expect(diff.locator("diffs-container")).toContainText(word);
    await page.screenshot({ path: test.info().outputPath("live.png") });
    await button("Maximize terminal panel").click();
    if (!live) {
      const size = async () => Promise.all([chat, diff, aside].map(async pane => (await pane.boundingBox())!.width));
      const [left, middle, right] = await size();
      const divider = page.getByRole("separator", { name: "Resize chat and diff" });
      const box = (await divider.boundingBox())!;
      const x = box.x + box.width / 2;
      const y = box.y + box.height / 2;
      await page.mouse.move(x, y);
      await page.mouse.down();
      await page.mouse.move(x - 45, y, { steps: 5 });
      await page.mouse.up();
      const [narrower, wider] = await size();
      expect(narrower).toBeLessThan(left - 25);
      expect(wider).toBeGreaterThan(middle + 25);
      const fileDivider = page.getByRole("separator", { name: "Resize diff and changed files" });
      await fileDivider.press("ArrowLeft");
      expect((await size())[2]).toBeGreaterThan(right);
      await fileDivider.press("ArrowRight");
      await diff.getByRole("button", { name: "File", exact: true }).click();
      await expect(diff.locator(".monaco-editor .view-lines")).toContainText(word);
      await diff.getByRole("button", { name: "Diff", exact: true }).click();
      await aside.getByRole("button", { name: "Mark viewed" }).click();
      await expect(aside.getByRole("button", { name: "Mark unseen" })).toBeVisible();
      await aside.getByRole("searchbox").fill("new");
      await expect(aside.getByRole("button", { name: /src\/note.txt/ })).toHaveCount(0);
    }
    await aside.getByRole("button", { name: /new.txt/ }).click();
    await aside.getByRole("searchbox").clear();
    await expect(diff.getByText("new.txt", { exact: true })).toBeVisible();
    await expect(diff.locator("diffs-container")).toContainText(word);
    await page.screenshot({ path: test.info().outputPath("full.png") });
    if (!live) {
      const size = page.viewportSize()!;
      const width = (await chat.boundingBox())!.width;
      const divider = page.getByRole("separator", { name: "Resize diff and changed files" });
      await page.setViewportSize({ width: 1024, height: size.height });
      await expect(divider).toHaveAttribute("aria-orientation", "horizontal");
      const height = (await diff.boundingBox())!.height;
      await divider.press("ArrowUp");
      expect((await diff.boundingBox())!.height).toBeLessThan(height);
      await expect(diff.locator("diffs-container")).toContainText(word);
      // At a narrow split width the reply actions should still share a single row.
      const controls = chat.getByRole("group", { name: "Chat reply" });
      const attach = controls.getByRole("button", { name: "Attach context" });
      const submit = controls.locator('button[type="submit"]');
      await expect(submit).toBeInViewport();
      await expect.poll(async () => Math.abs((await attach.boundingBox())!.y - (await submit.boundingBox())!.y)).toBeLessThan(2);
      await page.screenshot({ path: test.info().outputPath("stacked.png") });
      await page.setViewportSize(size);
      await expect(divider).toHaveAttribute("aria-orientation", "vertical");
      await expect.poll(async () => Math.abs((await chat.boundingBox())!.width - width)).toBeLessThan(2);
    }
    await diff.getByRole("button", { name: "Follow up" }).click();
    await expect(dialog).toBeHidden();
    await expect(reply).toBeFocused();
    await chat.getByRole("button", { name: /^Remove .*new.txt/ }).click();
    await button("Close agent diff").click();
    await button("Hide agent changes").click();
    await expect(aside).toBeHidden();
    await button("Toggle agent changes").click();
    await expect(aside).toContainText("new.txt");
    await expect(task.locator("[data-program-state]")).toHaveText("Done", { timeout: live ? 90000 : 20000 });
    await expect(chat.getByRole("button", { name: "Copy response" }).last()).toBeVisible();
    if (!live) {
      await expect(chat.getByText("both files", { exact: true })).toBeVisible();
      const group = chat.locator("summary").filter({ hasText: "2 commands · 1 search · 1 fetch · 1 read" });
      const search = chat.getByRole("button", { name: "Find references" });
      await expect(search).toBeHidden();
      await group.press("Enter");
      await expect(search).toBeVisible();
      await group.press("Enter");
      for (const kind of ["move", "delete", "think", "switch_mode"]) {
        await expect(chat.getByRole("button", { name: "Example " + kind })).toBeVisible();
      }
      await expect(chat.getByRole("group", { name: "Waiting for index · Unfinished" })).toBeVisible();
      const failure = chat.getByRole("group", { name: "Check snapshot · Failed" });
      await expect(failure).toContainText("Check failed");
      await failure.getByRole("button", { name: "Check snapshot" }).press("Enter");
      await expect(failure).toContainText("check-log");
      await expect(failure).toContainText("Check details");
      await expect(failure.locator("a")).toHaveCount(0);
      await expect(failure.getByRole("button", { name: "Copy tool output" })).toBeVisible();
      const edit = chat.getByRole("button", { name: "Update note" });
      await expect(chat.locator("diffs-container")).toHaveCount(0);
      await edit.click();
      await expect(chat.locator("diffs-container")).toContainText("original");
      await expect(chat.locator("diffs-container")).toContainText(word);
      await edit.scrollIntoViewIfNeeded();
      await page.screenshot({ path: test.info().outputPath("tool-details.png") });
      await edit.click();
      await page.getByRole("button", { name: /^Agent runs\b/ }).click();
      await button("Review changes for demo").click();
      await expect(page.getByRole("dialog")).toHaveCount(0);
      await expect(diff.locator("diffs-container")).toContainText(word);
      await expect(chat.getByText("both files", { exact: true })).toBeVisible();
      await button("Close agent diff").click();
    }
    await page.screenshot({ path: test.info().outputPath("chat-done.png") });
    await reply.fill("Draft for this conversation");
    await button("Terminal output").click();
    await expect(chat).toBeHidden();
    await expect(terminal).toBeVisible();
    await button("Show chat").click();
    await expect(reply).toHaveValue("Draft for this conversation");
    await reply.fill("");
    await expect(reply).toBeFocused();
    await expect(dialog).toBeHidden();
    if (!live) {
      await chat.getByRole("button", { name: "Run options" }).click();
      const direct = chat.getByRole("checkbox", { name: /Skip confirmation/ });
      await direct.check();
      await expect(chat.getByRole("button", { name: "Send follow-up" })).toBeVisible();
      await direct.uncheck();
      await chat.getByRole("button", { name: "Run options" }).click();
      await reply.press("@");
      const search = page.getByLabel("Find context");
      await search.fill("note.txt");
      await page.getByRole("dialog").filter({ has: search }).getByRole("button", { name: "src/note.txt", exact: true }).click();
      await expect(chat.getByRole("button", { name: /^Remove src\/note.txt/ })).toBeVisible();
      await chat.getByRole("button", { name: "Model" }).click();
      await page.getByRole("menuitem", { name: "Refresh from adapter" }).click();
      await expect(chat.getByText("Loading models…")).toBeHidden();
      await chat.getByRole("button", { name: "Model" }).click();
      await page.getByRole("menuitemradio", { name: "Custom…" }).click();
      await chat.getByLabel("Custom model").fill("test-model");
    }
    await chat.getByRole("button", { name: "Effort" }).click();
    await page.getByRole("menuitemradio", { name: "Medium", exact: true }).click();
    if (live) {
      // The second prompt omits the proof so only the resumed session knows it.
      await reply.fill("Without using tools, reply with only the eight characters you wrote to both files.");
      await reply.press("Enter");
      await expect(chat.locator("article")).toHaveCount(2);
      await expect(chat.locator("article").last()).toContainText(word, { timeout: 90000 });
      if (model) await expect(chat.locator("article").first()).toContainText(model + " · low");
    } else {
      await reply.fill("Check this");
      await reply.press("Shift+Enter");
      await reply.pressSequentially("again");
      await expect(reply).toHaveValue("Check this\nagain");
      await reply.press("Enter");
      await expect(approval).toContainText("test-model · medium effort");
      await expect(approval).toContainText("original");
      await approval.getByRole("button", { name: "Cancel" }).click();
      await expect(reply).toHaveValue("Check this\nagain");
      await chat.getByRole("button", { name: "Review follow-up" }).click();
      await approval.getByRole("button", { name: "Confirm" }).click();
      await expect(chat.locator("article").last()).toContainText("Resumed with context");
      expect(JSON.parse(readFileSync(path.join(root, "resumed-args"), "utf8"))).toMatchObject([
        { method: "initialize" }, { method: "session/new" }, { method: "session/prompt", params: { sessionId: session } },
        { method: "session/set_config_option", params: { configId: "model", value: "test-model" } },
        { method: "session/set_config_option", params: { configId: "thought_level", value: "medium" } },
        { method: "session/prompt", params: { sessionId: session } },
      ]);
      await expect(chat).not.toContainText("do not duplicate history");
    }
    await expect(chat.locator("article").last()).toContainText("medium");
    await expect(chat.getByRole("button", { name: "Model" })).toBeVisible({ timeout: 90000 });
    await expect(reply).toHaveValue("");
    await page.screenshot({ path: test.info().outputPath("chat-resumed.png") });
    const checkout = readdirSync(root).find(dir => dir.startsWith("project-crab-demo-"))!;
    for (const file of ["new.txt", "src/note.txt"]) expect(readFileSync(path.join(root, checkout, file), "utf8")).toBe(word + "\n");
    expect(git("status", "--porcelain")).toBe("M local.txt");
    expect(readFileSync(path.join(repo, "local.txt"), "utf8")).toBe("dirty");

    // Only the fixture may write to the shared checkout. Confirm switching
    // between an interactive preset and the managed task changes the diff source.
    if (!live) {
      await button("Back to parent terminal").click();
      await button("Terminal presets").click();
      await page.getByRole("menuitem", { name: "OpenAI Codex", exact: true }).press("ArrowRight");
      await page.getByRole("menuitem", { name: /Launch OpenAI Codex/ }).press("Enter");
      await expect(aside).toContainText("Shared checkout");
      await expect(aside.getByRole("button", { name: /local.txt/ })).toContainText("Pre-existing");
      await expect(aside.getByRole("button", { name: /new.txt/ })).not.toContainText("Pre-existing");
      writeFileSync(path.join(repo, "new.txt"), "shared edit\n");
      await aside.getByRole("button", { name: /new.txt/ }).click();
      await expect(diff.locator("diffs-container")).toContainText("shared edit");
      await button("Close agent diff").click();
      await task.click();
      await expect(aside).toContainText("demo");
      await aside.getByRole("button", { name: /new.txt/ }).click();
      await expect(diff.locator("diffs-container")).toContainText(word);
      await expect(aside).not.toContainText("local.txt");
      if (!keyring) return;
      await app.evaluate(async ({ safeStorage }, realHome) => {
        const saved = process.env.HOME;
        process.env.HOME = realHome;
        try {
          if (!await safeStorage.isAsyncEncryptionAvailable()) throw new Error("Keyring unavailable");
        } finally { process.env.HOME = saved; }
      }, homedir());
      await chat.getByRole("button", { name: "Session details" }).last().click();
      await button("Save chat on this device").click();
      await expect(button("Delete saved chat")).toBeVisible();
      await page.keyboard.press("Escape");
      await task.getByRole("button", { name: "Close terminal" }).click();
      await expect(chat).toBeHidden();
      await page.getByRole("button", { name: /^Agent runs/ }).first().click();
      await button("Open chat").click();
      await expect(chat.locator("article")).toHaveCount(2);
      await expect(chat).toContainText("Resumed with context");
      await chat.getByRole("button", { name: "Session details" }).last().click();
      await button("Delete saved chat").click();
      await expect(button("Save chat on this device")).toBeVisible();
    }
  } finally {
    if (!page.isClosed()) await page.screenshot({ path: test.info().outputPath("final.png") });
    await app.close();
    if (keyring) {
      const { AsyncEntry } = await import("@napi-rs/keyring");
      await new AsyncEntry("dev.crab.desktop.native", profile).deletePassword();
    }
    await closeFixtureDaemon(profile);
    rmSync(root, { recursive: true, force: true });
  }
}
