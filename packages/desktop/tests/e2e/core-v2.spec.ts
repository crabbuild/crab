import { desktopApp, type NativeApplication } from "./native-app";
import { chooseSelect } from "../helpers/select";
import { test, expect, type Page } from "@playwright/test";
import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, mkdirSync, writeFileSync, readFileSync, realpathSync, rmSync, cpSync } from "node:fs";
import * as path from "node:path";
import { tmpdir } from "node:os";
import { createHash, randomUUID } from "node:crypto";
import { daemonDirectory } from "../../services/daemon/daemon-sessions";
import { PROTOCOL_VERSION } from "../../services/daemon/protocol";
import { call, closeFixtureDaemon, packagedExecutable } from "./packaged-app";

const desktopVersion: string = JSON.parse(readFileSync(path.resolve(__dirname, "../../package.json"), "utf8")).version;
async function expectDaemonReady(page: Page): Promise<void> {
  // The packaged window opens before the main process registers PTY IPC.
  await expect.poll(() => page.evaluate(async () => {
    try { return (await window.crab.getPtyMode()).resolvedMode; }
    catch (error) {
      if (!(error instanceof Error) || !error.message.includes("No handler registered")) throw error;
      return undefined;
    }
  })).toBe("daemon");
}

async function closeFixtureTerminals(application: NativeApplication, directory: string): Promise<void> {
  const repoPath = realpathSync(directory);
  const page = await application.firstWindow();
  const sessions = await page.evaluate(repoPath => window.crab.termListDaemonSessions(repoPath), repoPath);
  // App quit detaches durable PTYs. Explicitly terminate only this fixture's
  // repository sessions before deleting directories their shells still own.
  await page.evaluate(async ({ sessions, repoPath }) => {
    await Promise.all(sessions.map(session => window.crab.termKillDaemonSession(session.daemonSessionId, repoPath)));
  }, { sessions, repoPath });
  await expect.poll(() => sessions.filter(session => {
    if (!session.pid) throw new Error("Fixture terminal has no process identity");
    try { process.kill(session.pid, 0); return true; }
    catch (error: unknown) {
      if ((error as NodeJS.ErrnoException).code !== "ESRCH") throw error;
      return false;
    }
  }).map(session => session.pid), { timeout: 10_000 }).toEqual([]);
}


test("workflow sidebar manages files, flushes edits, and runs cross-file dependencies", async () => {
  test.setTimeout(120_000);
  const root = mkdtempSync(path.join(process.env.CARGO_TARGET_DIR ?? tmpdir(), "desktop-workflow-management-"));
  const repo = path.join(root, "repo");
  const home = path.join(root, "home");
  mkdirSync(repo);
  mkdirSync(home);
  execFileSync("git", ["init", "--initial-branch=main"], { cwd: repo });
  const command = (script: string) => JSON.stringify({ argv: ["node", "-e", script] });
  writeFileSync(path.join(repo, "prepare.workflow.yaml"), `stages:
  fetch:
    cmd: ${command("require('fs').writeFileSync('raw.txt', 'raw')")}
    outs: [raw.txt]
  clean:
    cmd: ${command("const fs=require('fs'); fs.writeFileSync('clean.txt', fs.readFileSync('raw.txt'))")}
    deps: [raw.txt]
    outs: [clean.txt]
  enrich:
    cmd: ${command("const fs=require('fs'); fs.writeFileSync('enriched.txt', fs.readFileSync('raw.txt'))")}
    deps: [raw.txt]
    outs: [enriched.txt]
  package:
    cmd: ${command("require('fs').writeFileSync('features.txt', 'prepared')")}
    deps: [clean.txt, enriched.txt]
    outs: [features.txt]
`);
  writeFileSync(path.join(repo, "train.workflow.yaml"), `stages:
  fit:
    cmd: ${command("const fs=require('fs'); fs.writeFileSync('model.txt', fs.readFileSync('features.txt'))")}
    outs: [model.txt]
`);
  const application = await desktopApp.launch({
    executablePath: packagedExecutable(), args: [`--user-data-dir=${path.join(root, "profile")}`],
    env: { ...process.env, HOME: home, USERPROFILE: home, CRAB_CACHE_DIR: path.join(root, "cache") },
  });
  try {
    const page = await application.firstWindow();
    const errors: string[] = [];
    page.on("pageerror", error => errors.push(error.message));
    await page.getByRole("button", { name: "Skip", exact: true }).click();
    await page.getByRole("button", { name: "No thanks", exact: true }).click();
    await expect.poll(async () => { try { return (await call(page, "ping", {})).pong; } catch { return undefined; } }).toBe(desktopVersion);
    const handle = await call(page, "open_local", { repo_id: "workflow-management", path: repo });
    await page.evaluate(({ handle, repo }) => window.dispatchEvent(new CustomEvent("crab:repo-opened", { detail: { handle, path: repo } })), { handle, repo });
    await page.getByRole("navigation", { name: "Primary", exact: true }).getByRole("button", { name: "Data Workflows", exact: true }).click();
    const sidebar = page.getByRole("complementary", { name: "Workflows", exact: true });
    const files = sidebar.getByRole("navigation", { name: "Workflow files", exact: true });
    const select = (name: string) => files.getByRole("button").filter({ hasText: name }).click();
    await expect(page.locator(".react-flow__node")).toHaveCount(4);
    await expect.poll(async () => (await page.locator(".react-flow__node").first().boundingBox())?.width ?? 0).toBeGreaterThan(150);
    const bounds = await page.locator(".react-flow__node").evaluateAll(nodes => nodes.map(node => {
      const rect = node.getBoundingClientRect(); return { x: rect.x, y: rect.y, width: rect.width, height: rect.height };
    }));
    for (const a of bounds) for (const b of bounds) {
      if (a === b) continue;
      expect(a.x + a.width <= b.x || b.x + b.width <= a.x || a.y + a.height <= b.y || b.y + b.height <= a.y).toBe(true);
    }
    await page.screenshot({ path: test.info().outputPath("workflow-layout-branches.png") });
    await select("train.workflow.yaml");
    await page.locator('.react-flow__node[data-id="fit"]').click();
    const inspector = page.getByRole("complementary", { name: "Stage properties", exact: true });
    await chooseSelect(
      inspector.getByRole("combobox", { name: "Use a workflow output", exact: true }),
      "features.txt",
    );
    await inspector.getByRole("textbox", { name: "Stage command", exact: true }).fill(JSON.stringify(["node", "-e", "const fs=require('fs'); setTimeout(() => fs.writeFileSync('model.txt', fs.readFileSync('features.txt', 'utf8') + 'trained'), 2000)"]));
    // Switch immediately, before the autosave debounce. Navigation must flush.
    await select("prepare.workflow.yaml");
    await expect(page.locator(".react-flow__node")).toHaveCount(4);
    expect(readFileSync(path.join(repo, "train.workflow.yaml"), "utf8")).toContain("trained");
    await expect(sidebar.getByRole("region", { name: "Used by", exact: true }).getByRole("button", { name: "train.workflow.yaml", exact: true })).toBeVisible();
    await select("train.workflow.yaml");
    await expect(page.getByRole("button", { name: "Undo (Ctrl+Z)", exact: true })).toBeDisabled();
    await expect(sidebar.getByRole("region", { name: "Depends on", exact: true }).getByRole("button", { name: "prepare.workflow.yaml", exact: true })).toBeVisible();
    await page.getByRole("button", { name: "Run All", exact: true }).click();
    await expect(sidebar.getByRole("button", { name: "New workflow", exact: true })).toBeDisabled();
    await expect(files.getByRole("button").filter({ hasText: "prepare.workflow.yaml" })).toBeDisabled();
    const navigation = page.getByRole("navigation", { name: "Primary", exact: true });
    await navigation.getByRole("button", { name: "Git", exact: true }).click();
    await expect(sidebar).toHaveCount(0);
    await navigation.getByRole("button", { name: "Data Workflows", exact: true }).click();
    await expect(page.getByRole("tabpanel", { name: "Editor", exact: true }).getByText("Completed", { exact: true })).toBeVisible({ timeout: 20_000 });
    expect(readFileSync(path.join(repo, "model.txt"), "utf8")).toBe("preparedtrained");
    await expect(page.getByRole("region", { name: "Workflow output", exact: true })).toContainText("prepare.package: Completed");
    await page.screenshot({ path: test.info().outputPath("workflow-cross-file-run.png") });

    await page.getByRole("tab", { name: "Status", exact: true }).click();
    const status = page.getByRole("tabpanel", { name: /Status/ });
    await expect(status.getByRole("row").filter({ hasText: "fit" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Run All", exact: true })).toHaveCount(1);
    await page.getByRole("tab", { name: "Editor", exact: true }).click();
    await sidebar.getByRole("button", { name: "New workflow", exact: true }).click();
    const form = sidebar.getByRole("form", { name: "New workflow", exact: true });
    await form.getByRole("textbox", { name: "Workflow path", exact: true }).fill("a.yml");
    await form.getByRole("button", { name: "Create workflow", exact: true }).click();
    await expect(form.getByRole("alert")).toContainText("name.workflow.yaml");
    expect(existsSync(path.join(repo, "a.yml"))).toBe(false);
    await form.getByRole("textbox", { name: "Workflow path", exact: true }).fill("experiment.workflow.yaml");
    await form.getByRole("button", { name: "Create workflow", exact: true }).click();
    await expect(page.locator('.react-flow__node[data-id="example"]')).toBeVisible();
    await page.locator('.react-flow__node[data-id="example"]').click();
    await inspector.getByRole("textbox", { name: "Stage command", exact: true }).fill("printf managed");
    await navigation.getByRole("button", { name: "Git", exact: true }).click();
    await expect.poll(() => readFileSync(path.join(repo, "experiment.workflow.yaml"), "utf8")).toContain("printf managed");
    await navigation.getByRole("button", { name: "Data Workflows", exact: true }).click();
    await expect(page.locator('.react-flow__node[data-id="example"]')).toBeVisible();
    await sidebar.getByRole("button", { name: "Rename experiment.workflow.yaml", exact: true }).click();
    const rename = sidebar.getByRole("form", { name: "Rename workflow", exact: true });
    await rename.getByRole("textbox", { name: "Workflow path", exact: true }).fill("report.workflow.yaml");
    await rename.getByRole("button", { name: "Rename workflow", exact: true }).click();
    await expect(files.getByRole("button").filter({ hasText: "report.workflow.yaml" })).toBeVisible();
    expect(existsSync(path.join(repo, "experiment.workflow.yaml"))).toBe(false);
    expect(readFileSync(path.join(repo, "report.workflow.yaml"), "utf8")).toContain("printf managed");
    await sidebar.getByRole("button", { name: "Delete report.workflow.yaml", exact: true }).click();
    await sidebar.getByRole("form", { name: "Delete workflow", exact: true }).getByRole("button", { name: "Delete workflow", exact: true }).click();
    await expect(files.getByRole("button").filter({ hasText: "report.workflow.yaml" })).toHaveCount(0);
    expect(existsSync(path.join(repo, "report.workflow.yaml"))).toBe(false);

    const choices = path.join(repo, "inputs.workflow.yaml");
    const definition = `stages:
  source:
    cmd: ${command("require('fs').writeFileSync('one', 'a'); require('fs').writeFileSync('two', 'b')")}
    outs: [one, two]
  consumer:
    cmd: ${command("require('fs').copyFileSync('two', 'result')")}
    outs: [result]
`;
    writeFileSync(choices, definition);
    await sidebar.getByRole("button", { name: "Refresh workflows", exact: true }).click();
    await select("inputs.workflow.yaml");
    const producer = page.locator('.react-flow__node[data-id="source"]');
    const consumer = page.locator('.react-flow__node[data-id="consumer"]');
    await producer.locator(".react-flow__handle.source").dragTo(consumer.locator(".react-flow__handle.target"));
    const chooser = page.getByRole("dialog", { name: "Choose an input for consumer" });
    await expect(chooser.getByRole("button", { name: "source:one" })).toBeVisible();
    await expect(chooser.getByRole("button", { name: "source:two" })).toBeVisible();
    await chooser.getByRole("button", { name: "Close", exact: true }).click();
    await expect(chooser).toHaveCount(0);
    await consumer.click();
    const name = inspector.getByRole("textbox", { name: "Stage name", exact: true });
    await name.fill("source");
    await name.press("Enter");
    await expect(inspector.getByRole("alert")).toContainText("already exists");
    await expect(name).toHaveValue("consumer");
    expect(readFileSync(choices, "utf8")).toBe(definition);
    const input = inspector.getByRole("combobox", { name: "Use a workflow output" });
    await chooseSelect(input, { label: "source:two" });
    await expect(inspector.getByRole("button", { name: "Remove dependency source:two" })).toBeVisible();
    await page.locator('.react-flow__node[data-id="source"]').click();
    await chooseSelect(input, { label: "consumer:result" });
    await expect(page.getByRole("alert").filter({ hasText: "dependency cycle" })).toBeVisible();
    await navigation.getByRole("button", { name: "Git", exact: true }).click();
    await expect.poll(() => readFileSync(choices, "utf8")).toMatch(/out: two/);
    expect(readFileSync(choices, "utf8")).not.toContain("out: result");
    await navigation.getByRole("button", { name: "Data Workflows", exact: true }).click();
    await expect(page.locator('.react-flow__node[data-id="consumer"]')).toBeVisible();
    await page.getByRole("button", { name: "Run All", exact: true }).click();
    await expect.poll(() => existsSync(path.join(repo, "result")) && readFileSync(path.join(repo, "result"), "utf8")).toBe("b");
    await expect(page.getByRole("tabpanel", { name: "Editor", exact: true }).getByText("Completed", { exact: true })).toBeVisible();

    writeFileSync(path.join(repo, "broken.workflow.yaml"), "stages: [");
    await sidebar.getByRole("button", { name: "Refresh workflows", exact: true }).click();
    await select("broken.workflow.yaml");
    await expect(page.getByRole("alert", { name: "Workflow error", exact: true })).toContainText("YAML parse error");
    await select("train.workflow.yaml");
    await expect(page.locator('.react-flow__node[data-id="fit"]')).toBeVisible();
    await sidebar.getByRole("textbox", { name: "Filter workflows", exact: true }).fill("no-match");
    await expect(sidebar.getByText("No matching workflows.", { exact: true })).toBeVisible();
    await sidebar.getByRole("textbox", { name: "Filter workflows", exact: true }).fill("");
    await page.setViewportSize({ width: 1024, height: 768 });
    await expect(page.getByRole("button", { name: "Run All", exact: true })).toBeInViewport();
    await page.screenshot({ path: test.info().outputPath("workflow-sidebar-narrow.png") });
    await page.evaluate(() => {
      const settings = JSON.parse(localStorage.getItem("crab.settings.v1") ?? "{}");
      localStorage.setItem("crab.settings.v1", JSON.stringify({ ...settings, theme: "light" }));
    });
    await page.reload();
    await page.getByRole("navigation", { name: "Primary", exact: true }).getByRole("button", { name: "Data Workflows", exact: true }).click();
    await select("prepare.workflow.yaml");
    await expect(page.locator("html")).toHaveClass(/theme-light/);
    await expect(page.locator(".react-flow__node")).toHaveCount(4);
    await page.screenshot({ path: test.info().outputPath("workflow-layout-light.png") });
    expect(errors).toEqual([]);
  } finally {
    await application.close();
    await closeFixtureDaemon(path.join(root, "profile"));
    rmSync(root, { recursive: true, force: true });
  }
});

test("workflow commands stream output and surface failures through the packaged runner", async () => {
  test.setTimeout(90_000);
  const root = mkdtempSync(path.join(process.env.CARGO_TARGET_DIR ?? tmpdir(), "desktop-workflow-output-"));
  const repo = path.join(root, "repo");
  const home = path.join(root, "home");
  mkdirSync(repo);
  mkdirSync(home);
  execFileSync("git", ["init", "--initial-branch=main"], { cwd: repo });
  const workflow = `stages:
  example:
    cmd: "echo helloxxxx"
    outs:
      - example.out
  xxxx:
    cmd: "echo hhhh"
    deps:
      - stage_out:
          stage: "example"
          out: "example.out"
`;
  writeFileSync(path.join(repo, "crab.yaml"), workflow);
  execFileSync("git", ["add", "crab.yaml"], { cwd: repo });
  execFileSync("git", ["-c", "user.name=Desktop test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false", "commit", "-m", "Workflow fixture"], { cwd: repo });
  const environment = { ...process.env };
  delete environment.CRAB_WORKFLOW_ENABLED;
  const application = await desktopApp.launch({
    executablePath: packagedExecutable(), args: [`--user-data-dir=${path.join(root, "profile")}`],
    env: { ...environment, HOME: home, USERPROFILE: home, CRAB_CACHE_DIR: path.join(root, "cache") },
  });
  try {
    const page = await application.firstWindow();
    const rendererErrors: string[] = [];
    page.on("pageerror", error => rendererErrors.push(error.message));
    await page.getByRole("button", { name: "Skip", exact: true }).click();
    await page.getByRole("button", { name: "No thanks", exact: true }).click();
    await expect.poll(async () => {
      try { return (await call(page, "ping", {})).pong; } catch { return undefined; }
    }).toBe(desktopVersion);
    await page.evaluate(async repo => {
      const handle = await window.crab.rpc("open_local", { repo_id: "workflow-output", path: repo });
      window.dispatchEvent(new CustomEvent("crab:repo-opened", { detail: { handle, path: repo } }));
    }, repo);
    const primary = page.getByRole("navigation", { name: "Primary", exact: true });
    await primary.getByRole("button", { name: "Data Workflows", exact: true }).click();
    await page.getByRole("button", { name: "Run All", exact: true }).click();
    await expect(page.getByRole("tabpanel", { name: "Editor", exact: true }).getByText("Completed", { exact: true })).toBeVisible();
    const output = page.getByRole("region", { name: "Workflow output", exact: true });
    await expect(output.getByText("helloxxxx", { exact: true })).toBeVisible();
    await expect(output.getByText("hhhh", { exact: true })).toBeVisible();
    await expect(output.getByText("example: Completed", { exact: true })).toBeVisible();
    expect(readFileSync(path.join(repo, "example.out"), "utf8")).toBe("helloxxxx\n");
    await page.screenshot({ path: test.info().outputPath("workflow-output-success.png") });

    await primary.getByRole("button", { name: "Files", exact: true }).click();
    const failedCommand = { argv: [process.execPath, "-e", "console.error('stage-failure'); process.exit(7)"] };
    writeFileSync(path.join(repo, "crab.yaml"), workflow.replace('cmd: "echo hhhh"', `cmd: ${JSON.stringify(failedCommand)}`));
    await primary.getByRole("button", { name: "Data Workflows", exact: true }).click();
    await page.getByRole("button", { name: "Run All", exact: true }).click();
    await expect(page.getByRole("tabpanel", { name: "Editor", exact: true }).getByText("Failed", { exact: true })).toBeVisible();
    await expect(output.getByText("stage-failure", { exact: true })).toBeVisible();
    await expect(output.getByRole("alert")).toBeVisible();
    await expect(output.getByText(/xxxx: Failed/)).toBeVisible();
    await expect(output.getByText("helloxxxx", { exact: true })).toHaveCount(0);
    await expect(output.getByText("Run a workflow to see output here.", { exact: true })).toHaveCount(0);
    await page.screenshot({ path: test.info().outputPath("workflow-output-failure.png") });

    await page.getByRole("button", { name: "Ask about logs" }).click();
    const composer = page.locator("[data-agent-composer]");
    await composer.getByRole("button", { name: /^crab.yaml · last 100/ }).click();
    await expect(composer).toContainText("stage-failure");
    await composer.getByRole("button", { name: "Hide agent composer" }).click();

    mkdirSync(path.join(repo, ".crab"), { recursive: true });
    writeFileSync(path.join(repo, ".crab", "local.toml"), "[workflow]\nenabled = false\n");
    await page.getByRole("button", { name: "Run All", exact: true }).click();
    await expect(output.getByRole("alert")).toContainText("workflow feature is disabled");
    await expect(output.getByText("stage-failure", { exact: true })).toHaveCount(0);
    expect(rendererErrors).toEqual([]);
  } finally {
    await application.close();
    await closeFixtureDaemon(path.join(root, "profile"));
    rmSync(root, { recursive: true, force: true });
  }
});

test("packaged desktop opens and reads a real repository through its v2 agent", async () => {
  test.setTimeout(60_000);
  const executablePath = packagedExecutable();
  const root = mkdtempSync(path.join(tmpdir(), "crab-desktop-smoke-"));
  const cache = path.join(root, "cache");
  const home = path.join(root, "home");
  mkdirSync(cache);
  mkdirSync(home);
  const git = (args: string[]) => execFileSync("git", args, { cwd: root });
  git(["init", "--initial-branch=main"]);
  writeFileSync(path.join(root, "desktop-smoke.txt"), "Crab Desktop v2 real-sidecar smoke\n");
  writeFileSync(path.join(root, "README.md"), "# Crab markdown preview\n\nOne set of mode controls.\n");
  git(["add", "desktop-smoke.txt", "README.md"]);
  git(["config", "user.name", "Desktop test"]);
  git(["config", "user.email", "test@example.invalid"]);
  git(["config", "commit.gpgsign", "false"]);
  git(["commit", "-m", "Desktop fixture"]);
  git(["branch", "topic"]);
  writeFileSync(path.join(root, "notes.txt"), "Review notes\n");
  // Chromium may initialize Keychain while opening Settings on macOS.
  // This fixture exercises navigation and PTY recovery with an unsigned app.
  const application = await desktopApp.launch({
    executablePath, args: [`--user-data-dir=${path.join(root, "profile")}`, "--use-mock-keychain"],
    env: { ...process.env, HOME: home, USERPROFILE: home, CRAB_PTY_MODE: "auto", CRAB_CACHE_DIR: cache },
  });
  try {
    expect(await application.evaluate(({ app }) => app.getVersion())).toBe(desktopVersion);
    const page = await application.firstWindow();
    page.on("pageerror", error => console.error("Renderer failure:", error.stack));
    page.on("console", message => { if (message.type() === "error") console.error("Renderer console:", message.text()); });
    await expect(page.locator("#root > *").first()).toBeVisible();
    await page.getByRole("button", { name: "Skip", exact: true }).click();
    await page.getByRole("button", { name: "No thanks", exact: true }).click();
    await expect.poll(() => page.evaluate(async () => {
      const bridge = (window as unknown as { crab: { rpc: (method: string, params: unknown) => Promise<{ pong?: string }> } }).crab;
      try { return (await bridge.rpc("ping", {})).pong; } catch { return undefined; }
    })).toBe(desktopVersion);
    await expectDaemonReady(page);
    const text = await page.evaluate(async root => {
      const bridge = (window as unknown as { crab: { rpc: (method: string, params: unknown) => Promise<Record<string, unknown>> } }).crab;
      const handle = await bridge.rpc("open_local", { repo_id: "smoke", path: root });
      window.dispatchEvent(new CustomEvent("crab:repo-opened", { detail: { handle, path: root } }));
      return bridge.rpc("read_text", { repo_id: "smoke", path: "desktop-smoke.txt" });
    }, root);
    expect(text.text).toBe("Crab Desktop v2 real-sidecar smoke\n");
    const activity = await call(page, "git_activity", { repo_id: "smoke" });
    expect(activity.days).toEqual([expect.objectContaining({ count: 1 })]);
    await expect(page.getByText(path.basename(root), { exact: true }).first()).toBeVisible();
    await expect(page.getByRole("button", { name: "Kanban Board", exact: true })).toHaveCount(0);
    expect(await page.evaluate(() => Object.hasOwn(window.crab, "kanban"))).toBe(false);
    await expect(page.getByRole("button", { name: "Chat", exact: true })).toHaveCount(0);
    expect(await page.evaluate(() => ["orchestrator", "agentWorkflows", "skills", "agentSessions"].filter(key => Object.hasOwn(window.crab, key)))).toEqual([]);
    const primary = page.getByRole("navigation", { name: "Primary", exact: true });
    await expect(primary.getByRole("button", { name: "Files", exact: true })).toHaveAttribute("aria-pressed", "true");
    await expect(page.getByRole("button", { name: "Explorer", exact: true })).toHaveAttribute("aria-pressed", "true");
    await expect(page.locator('[role="treeitem"][data-item-path="desktop-smoke.txt"]')).toBeVisible();
    await primary.getByRole("button", { name: "Git", exact: true }).click();
    await expect(page.getByRole("button", { name: "Changes", exact: true })).toHaveAttribute("aria-pressed", "true");
    await page.getByText("notes.txt", { exact: true }).first().hover();
    await page.getByRole("button", { name: "Stage notes.txt", exact: true }).click();
    await expect.poll(() => git(["diff", "--cached", "--name-only"]).toString().trim()).toBe("notes.txt");
    await expect(page.getByText("Add message", { exact: true })).toBeVisible();
    await page.getByLabel("Commit subject", { exact: true }).fill("Add review notes");
    await expect(page.getByText("Ready to commit", { exact: true })).toBeVisible();
    await page.getByRole("button", { name: "Commit staged changes", exact: true }).click();
    await expect.poll(() => git(["log", "-1", "--format=%s"]).toString().trim()).toBe("Add review notes");
    expect(git(["show", "HEAD:notes.txt"]).toString()).toBe("Review notes\n");
    const repositories = page.getByLabel("Repository list", { exact: true });
    await expect(repositories).toContainText(path.basename(root));
    await page.getByRole("button", { name: "Collapse Repositories", exact: true }).click();
    await expect(repositories).toHaveCount(0);
    await page.getByRole("button", { name: "Show Repositories", exact: true }).click();
    await expect(repositories).toBeVisible();
    await page.setViewportSize({ width: 1280, height: 820 });
    await expect(page.getByRole("navigation", { name: "Primary", exact: true }).getByRole("button", { name: "Health & Diagnostics", exact: true })).toHaveCount(0);
    await page.getByRole("button", { name: "Settings", exact: true }).click();
    await page.getByRole("button", { name: "Diagnostics", exact: true }).click();
    const healthReport = page.getByRole("region", { name: "Health & Diagnostics", exact: true });
    await expect(healthReport.getByRole("heading", { name: "Health & Diagnostics", exact: true })).toBeVisible();
    await expect(healthReport.getByText("Repository Service Version", { exact: true })).toBeVisible();
    await expect(healthReport.getByText(desktopVersion, { exact: true }).first()).toBeVisible();
    await expect(healthReport.getByText(cache, { exact: true })).toBeVisible();
    const refreshHealth = healthReport.getByRole("button", { name: "Refresh health data", exact: true });
    await refreshHealth.click();
    await expect(refreshHealth).toBeEnabled();
    await expect(healthReport.getByRole("button", { name: "Copy diagnostics to clipboard", exact: true })).toBeVisible();
    await expect(page.getByRole("heading", { name: "PTY Daemon", exact: true, level: 3 })).toBeVisible();
    await page.screenshot({ path: test.info().outputPath("diagnostics-in-settings.png") });
    await page.getByRole("navigation", { name: "Primary", exact: true }).getByRole("button", { name: "Files", exact: true }).click();
    await page.screenshot({ path: test.info().outputPath("repository-opened.png") });
    await page.locator('[role="treeitem"][data-item-path="desktop-smoke.txt"]').click();
    await expect(page.getByText("Crab Desktop v2 real-sidecar smoke", { exact: true }).first()).toBeVisible();
    await page.locator('[role="treeitem"][data-item-path="README.md"]').click();
    await page.getByRole("button", { name: "Preview", exact: true }).click();
    await expect(page.getByRole("heading", { name: "Crab markdown preview", exact: true })).toBeVisible();
    await expect(page.getByRole("button", { name: "Rendered", exact: true })).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Source", exact: true })).toHaveCount(0);
    await page.screenshot({ path: test.info().outputPath("markdown-single-toolbar.png") });
    await page.getByRole("button", { name: "Edit", exact: true }).click();
    await expect(page.locator(".monaco-editor:visible")).toBeVisible();
    expect(readFileSync(path.join(root, "README.md"), "utf8")).toBe("# Crab markdown preview\n\nOne set of mode controls.\n");
    await page.screenshot({ path: test.info().outputPath("desktop-v2.png") });
    await expect(primary.getByRole("button", { name: "Data Workflows", exact: true })).toBeVisible();
    await expect(primary.getByRole("button", { name: "SSH Connections", exact: true })).toBeVisible();
    await expect(primary.getByRole("button", { name: "Terminal", exact: true })).toBeVisible();
    await expect(primary.getByRole("button", { name: "More tools", exact: true })).toHaveCount(0);
    await primary.getByRole("button", { name: "Git", exact: true }).click();
    const gitNavigation = page.getByRole("navigation", { name: "Git", exact: true });
    await gitNavigation.getByRole("button", { name: "History", exact: true }).click();
    await expect(gitNavigation.getByRole("button", { name: "History", exact: true })).toHaveAttribute("aria-pressed", "true");
    await expect(gitNavigation.getByRole("button")).toHaveText(["Changes", "History", "Branches", "Worktrees", "Stashes"]);
    await gitNavigation.getByRole("button", { name: "Branches", exact: true }).click();
    await expect(page.getByRole("button", { name: "Branches & Worktrees", exact: true })).toHaveCount(0);
    await expect(page.getByRole("tab", { name: "Branches", exact: true })).toHaveCount(0);
    await page.getByRole("option").filter({ hasText: "topic" }).click();
    await expect(page.getByRole("heading", { name: "topic", exact: true, level: 1 })).toBeVisible();
    await page.screenshot({ path: test.info().outputPath("git-branches.png") });
    await gitNavigation.getByRole("button", { name: "Worktrees", exact: true }).click();
    await expect(page.getByRole("heading", { name: "topic", exact: true, level: 1 })).toHaveCount(0);
    await expect(page.getByRole("tab", { name: "Worktrees", exact: true })).toHaveCount(0);
    await page.getByRole("button", { name: `View worktree ${path.basename(root)}`, exact: true }).click();
    await expect(page.getByRole("button", { name: "Close", exact: true })).toBeVisible();
    await page.screenshot({ path: test.info().outputPath("git-worktrees.png") });
    await page.setViewportSize({ width: 880, height: 560 });
    await expect(gitNavigation.getByRole("button", { name: "Branches", exact: true })).toBeVisible();
    await expect(gitNavigation.getByRole("button", { name: "Worktrees", exact: true })).toBeVisible();
    await page.screenshot({ path: test.info().outputPath("git-tabs-compact.png") });
    await page.setViewportSize({ width: 1280, height: 820 });
    await page.getByRole("button", { name: "Go back", exact: true }).click();
    await expect(gitNavigation.getByRole("button", { name: "Branches", exact: true })).toHaveAttribute("aria-pressed", "true");
    await expect(page.getByRole("heading", { name: "topic", exact: true, level: 1 })).toBeVisible();
    await page.getByRole("button", { name: "Go forward", exact: true }).click();
    await expect(gitNavigation.getByRole("button", { name: "Worktrees", exact: true })).toHaveAttribute("aria-pressed", "true");
    await expect(page.getByRole("button", { name: "Close", exact: true })).toBeVisible();
    await expect(primary.getByRole("button", { name: "Git", exact: true })).toHaveAttribute("aria-pressed", "true");
    await page.reload();
    await expect(page.getByRole("navigation", { name: "Git", exact: true }).getByRole("button", { name: "Worktrees", exact: true })).toHaveAttribute("aria-pressed", "true");
    await primary.getByRole("button", { name: "Data Workflows", exact: true }).click();
    await expect(page.getByRole("button", { name: "Create Workflow", exact: true })).toBeVisible();
    await primary.getByRole("button", { name: "SSH Connections", exact: true }).click();
    await expect(page.getByRole("heading", { name: "SSH Remote Connections", exact: true })).toBeVisible();
    const writeShellPid = (file: string) => `node -e "require('fs').writeFileSync(process.argv[1],String(process.ppid))" "${file}"`;
    await primary.getByRole("button", { name: "Terminal", exact: true }).click();
    const terminalPage = page.getByRole("region", { name: "Terminal page", exact: true });
    await expect(terminalPage).toBeVisible();
    await expect(primary.getByRole("button", { name: "Terminal", exact: true })).toHaveAttribute("aria-pressed", "true");
    const mainBounds = await page.getByRole("main").boundingBox();
    const terminalBounds = await terminalPage.boundingBox();
    expect(Math.abs(terminalBounds!.height - mainBounds!.height)).toBeLessThan(2);
    expect(Math.abs(terminalBounds!.y - mainBounds!.y)).toBeLessThan(2);
    await expect(page.locator('[data-panel-group-direction="vertical"]')).toHaveCount(0);
    await expect(terminalPage.locator("canvas:visible").first()).toBeVisible();
    const terminal = terminalPage.locator("textarea[aria-label='Terminal input']:visible").first();
    await terminal.focus();
    const proof = path.join(root, "terminal-proof.txt");
    await page.keyboard.type(writeShellPid(proof));
    await page.keyboard.press("Enter");
    await expect.poll(() => existsSync(proof) && readFileSync(proof, "utf8").trim().length > 0).toBe(true);
    const shellPid = readFileSync(proof, "utf8").trim();
    for (const [view, label] of [["changes", "Changes"], ["large-files", "Large Files"]]) {
      await terminal.focus();
      await page.keyboard.type("crab agent show " + view);
      await page.keyboard.press("Enter");
      await expect(page.getByRole("button", { name: label, exact: true })).toHaveAttribute("aria-pressed", "true");
      // RepoDetail selects the view before the app shell hides the terminal.
      await expect(terminalPage).toBeHidden();
      await page.keyboard.press("Control+Backquote");
      await expect(terminalPage).toBeVisible();
    }
    await primary.getByRole("button", { name: "Git", exact: true }).click();
    await expect(terminalPage).toBeHidden();
    await page.keyboard.press(process.platform === "darwin" ? "Meta+t" : "Control+t");
    await page.getByRole("button", { name: "Go back", exact: true }).click();
    await expect(terminalPage).toBeVisible();
    await page.keyboard.press("Control+Backquote");
    await expect(terminalPage).toBeHidden();
    await page.getByRole("banner").getByRole("button", { name: "Terminal", exact: true }).click();
    await expect(terminalPage).toBeVisible();
    const reopenedProof = path.join(root, "terminal-reopened-proof.txt");
    await terminal.focus();
    await page.keyboard.type(writeShellPid(reopenedProof));
    await page.keyboard.press("Enter");
    await expect.poll(() => existsSync(reopenedProof) ? readFileSync(reopenedProof, "utf8").trim() : "").toBe(shellPid);
    await expect(terminalPage.locator("canvas:visible").first()).toBeVisible();
    await page.setViewportSize({ width: 880, height: 560 });
    await page.screenshot({ path: test.info().outputPath("navigation-compact.png") });
    await page.reload();
    await expect(page.getByRole("region", { name: "Terminal page", exact: true })).toBeVisible();
    await expect(page.getByRole("navigation", { name: "Primary", exact: true }).getByRole("button", { name: "Terminal", exact: true })).toHaveAttribute("aria-pressed", "true");

  } finally {
    try { await closeFixtureTerminals(application, root); }
    finally { await application.close(); }
    await closeFixtureDaemon(path.join(root, "profile"));
    rmSync(root, { recursive: true, force: true });
  }
});

for (const deletion of ["before-launch", "after-launch"] as const) {
  test(`terminal recovers when an idle daemon's bundle is removed ${deletion}`, async () => {
    test.skip(process.platform !== "darwin", "macOS node-pty spawns through an on-disk helper");
    test.setTimeout(120_000);
    // Native Shell resolves the bundle path before deriving the daemon's runtime key.
    const executablePath = realpathSync(packagedExecutable());
    const root = realpathSync(mkdtempSync(path.join(process.env.CARGO_TARGET_DIR ?? tmpdir(), "terminal-runtime-recovery-")));
    const home = path.join(root, "home");
    const repository = path.join(root, "repository");
    const previousApp = path.join(root, "PreviousCrab.app");
    mkdirSync(home);
    mkdirSync(repository);
    execFileSync("git", ["init", "--initial-branch=main"], { cwd: repository });
    cpSync(path.resolve(path.dirname(executablePath), "../.."), previousApp, { recursive: true, verbatimSymlinks: true });
    const env = { ...process.env, HOME: home, USERPROFILE: home, CRAB_CACHE_DIR: path.join(root, "cache") };
    const profile = path.join(root, "profile");
    const controlRoot = path.join(profile, "daemon");
    const pidFile = (bundle: string) => path.join(
      daemonDirectory(controlRoot, path.join(bundle, "Contents/Resources/dist-services/daemon/daemon-main.cjs")),
      `daemon-v${PROTOCOL_VERSION}.pid`,
    );
    const previousPidFile = pidFile(previousApp);
    const currentPidFile = pidFile(path.resolve(path.dirname(executablePath), "../.."));
    let application: NativeApplication | undefined;
    let repositoryOpened = false;
    try {
      application = await desktopApp.launch({ executablePath: path.join(previousApp, "Contents/MacOS/Crab"), args: [`--user-data-dir=${profile}`], env });
      let page = await application.firstWindow();
      await page.getByRole("button", { name: "Skip", exact: true }).click();
      await page.getByRole("button", { name: "No thanks", exact: true }).click();
      await expectDaemonReady(page);
      const previous = JSON.parse(readFileSync(previousPidFile, "utf8")) as { pid: number; entryPath: string };
      expect(previous.entryPath.startsWith(previousApp)).toBe(true);
      const previousPid = previous.pid;
      await application.close();
      application = undefined;
      if (deletion === "before-launch") rmSync(previousApp, { recursive: true, force: true });
      application = await desktopApp.launch({ executablePath, args: [`--user-data-dir=${profile}`], env });
      page = await application.firstWindow();
      await expect.poll(async () => { try { return (await call(page, "ping", {})).pong; } catch { return undefined; } }).toBe(desktopVersion);
      if (deletion === "after-launch") {
        await expectDaemonReady(page);
        expect(JSON.parse(readFileSync(previousPidFile, "utf8")).pid).toBe(previousPid);
        expect(await application.evaluate((_, entry) => process.getBuiltinModule("fs").existsSync(entry), previous.entryPath)).toBe(true);
        rmSync(previousApp, { recursive: true, force: true });
        expect(await application.evaluate((_, entry) => process.getBuiltinModule("fs").existsSync(entry), previous.entryPath)).toBe(true);
      }
      // A sidecar ping can succeed before React subscribes to repository-open events.
      await expect(page.locator("aside").getByRole("button", { name: "Open Repository", exact: true })).toBeVisible();
      const handle = await call(page, "open_local", { repo_id: "runtime-recovery", path: repository });
      await page.evaluate(({ handle, repository }) => {
        window.dispatchEvent(new CustomEvent("crab:repo-opened", { detail: { handle, path: repository } }));
      }, { handle, repository });
      repositoryOpened = true;
      await page.getByRole("navigation", { name: "Primary", exact: true }).getByRole("button", { name: "Terminal", exact: true }).click();
      const terminal = page.getByRole("region", { name: "Terminal page", exact: true });
      const proof = path.join(root, "terminal-proof.txt");
      await expect(terminal.locator("textarea[aria-label='Terminal input']:visible").first()).toBeVisible({ timeout: 10_000 });
      await terminal.locator("textarea[aria-label='Terminal input']:visible").first().focus();
      await page.keyboard.type(`node -e "require('fs').writeFileSync(process.argv[1],process.cwd())" "${proof}"`);
      await page.keyboard.press("Enter");
      await expect.poll(() => (existsSync(proof) ? readFileSync(proof, "utf8") : "")).toBe(realpathSync(repository));
      expect(JSON.parse(readFileSync(currentPidFile, "utf8")).pid).not.toBe(previousPid);
      await page.screenshot({ path: test.info().outputPath("terminal-runtime-recovered.png") });
    } finally {
      if (application) {
        try { if (repositoryOpened) await closeFixtureTerminals(application, repository); }
        finally { await application.close(); }
      }
      await closeFixtureDaemon(path.join(root, "profile"));
      rmSync(root, { recursive: true, force: true });
    }
  });

}

test("terminal restore is isolated by profile and repository", async () => {
  test.setTimeout(60_000);
  const root = mkdtempSync(path.join(tmpdir(), "crab-terminal-isolation-"));
  const testHome = path.join(root, "home");
  const repository = path.join(root, "repository");
  mkdirSync(testHome);
  mkdirSync(repository);
  execFileSync("git", ["init", "--initial-branch=main"], { cwd: repository });
  const profile = path.join(root, "profile-a");
  const env = { ...process.env, HOME: testHome, USERPROFILE: testHome, CRAB_CACHE_DIR: path.join(root, "cache") };
  let application = await desktopApp.launch({ executablePath: packagedExecutable(), args: [`--user-data-dir=${profile}`], env });
  const savedLayout = { version: 1, tabs: [{ id: "old-tab", title: "Other repository shell", shell: "", cwd: path.join(root, "removed-repository") }], splits: [], activeTabIndex: 0 };
  try {
    let page = await application.firstWindow();
    await page.getByRole("button", { name: "Skip", exact: true }).click();
    await page.getByRole("button", { name: "No thanks", exact: true }).click();
    expect(await page.evaluate(layout => window.crab.termSaveState({ persistenceKey: "other-repository", layout, scrollbackData: { "old-tab": "saved scrollback" } }), savedLayout)).toEqual({ success: true });
    expect(await page.evaluate(() => window.crab.termRestoreState("other-repository"))).toEqual({ layout: savedLayout, scrollbackData: { "old-tab": "saved scrollback" } });
    await page.evaluate(() => window.crab.termClearSession("old-tab", "other-repository"));
    expect((await page.evaluate(() => window.crab.termRestoreState("other-repository"))).scrollbackData).toEqual({});
    expect((await page.evaluate(repository => window.crab.termRestoreState(repository), repository)).layout).toBeNull();
    await expect.poll(async () => { try { return (await call(page, "ping", {})).pong; } catch { return undefined; } }).toBe(desktopVersion);
    const handle = await call(page, "open_local", { repo_id: "terminal-isolation", path: repository });
    await page.evaluate(({ handle, repository }) => {
      window.dispatchEvent(new CustomEvent("crab:repo-opened", { detail: { handle, path: repository } }));
    }, { handle, repository });
    await page.getByRole("navigation", { name: "Primary", exact: true }).getByRole("button", { name: "Terminal", exact: true }).click();
    const terminal = page.getByRole("region", { name: "Terminal page", exact: true });
    await expect(terminal).toBeVisible();
    await expect(terminal.getByText("Other repository shell", { exact: true })).toHaveCount(0);
    await terminal.locator("textarea[aria-label='Terminal input']:visible").first().focus();
    const proof = path.join(root, "working-directory.txt");
    await page.keyboard.type(`node -e "require('fs').writeFileSync(process.argv[1],process.cwd())" "${proof}"`);
    await page.keyboard.press("Enter");
    await expect.poll(() => (existsSync(proof) ? readFileSync(proof, "utf8") : "")).toBe(realpathSync(repository));
    await page.screenshot({ path: test.info().outputPath("terminal-isolation.png") });
    await application.close();
    application = await desktopApp.launch({ executablePath: packagedExecutable(), args: [`--user-data-dir=${path.join(root, "profile-b")}`], env });
    page = await application.firstWindow();
    await page.getByRole("button", { name: "Skip", exact: true }).click();
    await page.getByRole("button", { name: "No thanks", exact: true }).click();
    expect((await page.evaluate(() => window.crab.termRestoreState("other-repository"))).layout).toBeNull();
    expect(existsSync(path.join(testHome, ".crab-desktop", "terminal-state.json"))).toBe(false);
  } finally {
    try { await closeFixtureTerminals(application, repository); }
    finally { await application.close(); }
    await closeFixtureDaemon(profile);
    await closeFixtureDaemon(path.join(root, "profile-b"));
    rmSync(root, { recursive: true, force: true });
  }
});

test("workspace sidebar filters, pins, remembers recents and restores collapse and scroll", async () => {
  test.setTimeout(90_000);
  const root = mkdtempSync(path.join(tmpdir(), "crab-workspace-navigation-"));
  const workspace = path.join(root, "workspace");
  const seed = path.join(root, "seed");
  const profile = path.join(root, "profile");
  mkdirSync(workspace);
  mkdirSync(seed);
  execFileSync("git", ["init", "--initial-branch=main"], { cwd: seed });
  writeFileSync(path.join(seed, "file.txt"), "Workspace navigation fixture\n");
  execFileSync("git", ["add", "file.txt"], { cwd: seed });
  execFileSync("git", ["-c", "user.name=Desktop test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false", "commit", "-m", "Workspace fixture"], { cwd: seed });
  for (let index = 1; index <= 30; index++) {
    execFileSync("git", ["clone", "--quiet", "--shared", seed, path.join(workspace, `repo-${String(index).padStart(2, "0")}`)]);
  }
  writeFileSync(path.join(workspace, "repo-25", "file.txt"), "Changed workspace fixture\n");
  const launch = () => desktopApp.launch({ executablePath: packagedExecutable(), args: [`--user-data-dir=${profile}`], env: { ...process.env, CRAB_CACHE_DIR: path.join(root, "cache") } });
  let application = await launch();
  try {
    let page = await application.firstWindow();
    await page.getByRole("button", { name: "Skip", exact: true }).click();
    await page.getByRole("button", { name: "No thanks", exact: true }).click();
    const toolbar = page.locator("aside").first();
    const toolbarActions = toolbar.getByRole("button");
    await expect(toolbarActions.nth(0)).toHaveAccessibleName("Open Repository");
    await expect(toolbarActions.nth(1)).toHaveAccessibleName("Open Workspace");
    await expect(toolbarActions.nth(2)).toHaveAccessibleName("Clone Repository");
    await page.evaluate(workspace => window.crab.workspace.open(workspace), workspace);
    const region = () => page.getByRole("region", { name: "workspace workspace", exact: true });
    await expect(region().getByRole("button", { name: "Pin repo-30", exact: true })).toBeAttached();
    const filter = page.getByRole("textbox", { name: "Filter repositories", exact: true });
    await filter.fill("repo-25");
    await expect(region().getByRole("button", { name: "Pin repo-01", exact: true })).toHaveCount(0);
    await region().getByRole("button", { name: "Pin repo-25", exact: true }).click();
    await expect(region().getByRole("list", { name: "workspace Pinned", exact: true })).toContainText("repo-25");
    await region().getByRole("button").filter({ hasText: /^repo-25/ }).click();
    await expect(page.getByRole("button", { name: "Repository overview", exact: true })).toContainText("repo-25");
    await expect(region().getByLabel("1 changed file", { exact: true })).toBeVisible({ timeout: 15_000 });
    const primary = page.getByRole("navigation", { name: "Primary", exact: true });
    await primary.getByRole("button", { name: "Git", exact: true }).click();
    await page.getByRole("button", { name: "History", exact: true }).click();
    await filter.fill("repo-26");
    await region().getByRole("button").filter({ hasText: /^repo-26/ }).click();
    await expect(region().getByRole("list", { name: "workspace Recent", exact: true })).toContainText("repo-26");
    await expect(page.getByRole("button", { name: "Explorer", exact: true })).toHaveAttribute("aria-pressed", "true");
    await filter.fill("repo-25");
    await region().getByRole("button").filter({ hasText: /^repo-25/ }).click();
    await expect(page.getByRole("button", { name: "History", exact: true })).toHaveAttribute("aria-pressed", "true");
    await filter.fill("does-not-exist");
    await expect(region().getByText("No matching repositories", { exact: true })).toBeVisible();
    await filter.press("Escape");
    await expect(filter).toHaveValue("");
    await region().getByRole("button", { name: "workspace workspace actions", exact: true }).click();
    await expect(page.getByRole("menuitem", { name: "Clone Repository to Workspace", exact: true })).toBeVisible();
    await page.getByRole("menuitem", { name: "Refresh Workspace", exact: true }).click();
    await expect(page.getByRole("button", { name: "Repository overview", exact: true })).toContainText("workspace");
    await expect(region().getByRole("list", { name: "workspace Pinned", exact: true })).toContainText("repo-25");
    await expect(region().getByRole("list", { name: "workspace Recent", exact: true })).toContainText("repo-26");
    await expect.poll(() => page.evaluate(() => Object.entries(localStorage).some(([key, value]) => key.startsWith("crab.workspaceSidebar.") && JSON.parse(value).recent["repo-26"] > 0))).toBe(true);
    await page.screenshot({ path: test.info().outputPath("workspace-sidebar-groups.png") });
    await region().getByRole("button", { name: "Collapse workspace", exact: true }).click();
    await expect(region().getByRole("button", { name: "Expand workspace", exact: true })).toBeVisible();
    await expect.poll(() => page.evaluate(() => Object.entries(localStorage).some(([key, value]) => key.startsWith("crab.workspaceSidebar.") && JSON.parse(value).collapsed === true))).toBe(true);
    await application.close({ persist: true });
    application = await launch();
    page = await application.firstWindow();
    page.on("pageerror", error => console.error("Renderer failure:", error.stack));
    page.on("console", message => { if (message.type() === "error") console.error("Renderer console:", message.text()); });
    await expect(region().getByRole("button", { name: "Expand workspace", exact: true })).toBeVisible({ timeout: 15_000 });
    await region().getByRole("button", { name: "Expand workspace", exact: true }).click();
    await expect(region().getByRole("list", { name: "workspace Pinned", exact: true })).toContainText("repo-25");
    await expect(region().getByRole("list", { name: "workspace Recent", exact: true })).toContainText("repo-26");
    await page.setViewportSize({ width: 880, height: 560 });
    await region().getByRole("button", { name: "Pin repo-30", exact: true }).focus();
    const repositoryList = page.getByLabel("Repository list", { exact: true });
    await expect.poll(() => repositoryList.evaluate(element => element.scrollTop)).toBeGreaterThan(100);
    const position = await repositoryList.evaluate(element => element.scrollTop);
    const flushed = await page.evaluate(async () => {
      await new Promise(requestAnimationFrame);
      const list = document.querySelector<HTMLElement>('[aria-label="Repository list"]')!;
      list.scrollTop = 0;
      list.dispatchEvent(new Event("scroll"));
      list.scrollTop = list.scrollHeight;
      window.dispatchEvent(new Event("beforeunload"));
      return { visible: list.scrollTop, saved: Object.entries(localStorage).filter(([key]) => key.startsWith("crab.repoSidebarScroll.")).map(([, value]) => Number(value)) };
    });
    expect(flushed.saved).toContain(flushed.visible);
    await page.screenshot({ path: test.info().outputPath("workspace-sidebar-compact.png") });
    await application.close({ persist: true });
    application = await launch();
    page = await application.firstWindow();
    await page.setViewportSize({ width: 880, height: 560 });
    await expect(region().getByRole("button", { name: "Pin repo-30", exact: true })).toBeAttached({ timeout: 15_000 });
    await expect.poll(() => page.getByLabel("Repository list", { exact: true }).evaluate(element => element.scrollTop)).toBeGreaterThan(position - 50);
    await page.getByRole("textbox", { name: "Filter repositories", exact: true }).fill("repo-25");
    await expect(region().getByRole("button", { name: "Pin repo-30", exact: true })).toHaveCount(0);
    const filteredPositions = await page.evaluate(() => {
      window.dispatchEvent(new Event("beforeunload"));
      return Object.entries(localStorage).filter(([key]) => key.startsWith("crab.repoSidebarScroll.")).map(([, value]) => Number(value));
    });
    expect(filteredPositions).toContain(flushed.visible);
  } finally {
    await application.close();
    rmSync(root, { recursive: true, force: true });
  }
});


test("native v2 add, push, remote reconstruction, clone and hydration", async () => {
  test.skip(!process.env.CRAB_SDK_TEST_S3_BUCKET, "Requires the isolated S3-compatible qualification fixture");
  test.setTimeout(180_000);
  const executablePath = packagedExecutable();
  const extension = process.platform === "win32" ? ".exe" : "";
  const resources = process.platform === "darwin" ? path.resolve(path.dirname(executablePath), "../Resources") : path.join(path.dirname(executablePath), "resources");
  const crab = path.join(resources, "agent", `crab${extension}`);
  const root = mkdtempSync(path.join(process.env.CARGO_TARGET_DIR ?? tmpdir(), "desktop-cloud-"));
  const source = path.join(root, "source");
  const clone = path.join(root, "clone");
  mkdirSync(source);
  const env = { ...process.env, PATH: `${path.dirname(crab)}${path.delimiter}${process.env.PATH ?? ""}` };
  const git = (args: string[]) => execFileSync("git", args, { cwd: source, env });
  const url = `crab://${process.env.CRAB_SDK_TEST_S3_BUCKET}/desktop/${randomUUID()}`;
  git(["init", "--initial-branch=main"]);
  git(["config", "user.name", "Desktop test"]);
  git(["config", "user.email", "test@example.invalid"]);
  git(["config", "commit.gpgsign", "false"]);
  execFileSync(crab, ["init", url], { cwd: source, env });
  execFileSync(crab, ["track", "*.bin"], { cwd: source, env });
  const bytes = Buffer.alloc(2 * 1024 * 1024);
  for (let index = 0; index < bytes.length; index++) bytes[index] = (index * 31 + (index >>> 9)) % 251;
  writeFileSync(path.join(source, "data.bin"), bytes);
  const digest = (data: Uint8Array) => createHash("sha256").update(data).digest("hex");
  // Deliberately wrong ambient credentials and placement prove the saved
  // connection is used by both SDK reads and CLI subprocesses.
  const appEnv = { ...env, AWS_ACCESS_KEY_ID: "invalid-ambient-access", AWS_SECRET_ACCESS_KEY: "invalid-ambient-secret", AWS_SESSION_TOKEN: "invalid-ambient-session", AWS_ENDPOINT_URL: "http://127.0.0.1:1", AWS_ENDPOINT_URL_S3: "http://127.0.0.1:1" };
  const application = await desktopApp.launch({ executablePath, env: appEnv, args: [`--user-data-dir=${path.join(root, "profile")}`] });
  try {
    const page = await application.firstWindow();
    await expect(page.locator("#root > *").first()).toBeVisible();
    await page.getByRole("button", { name: "Skip", exact: true }).click();
    await page.getByRole("button", { name: "No thanks", exact: true }).click();
    await expect.poll(async () => { try { return (await call(page, "ping", {})).pong; } catch { return undefined; } }).toBe(desktopVersion);
    expect(await application.evaluate(() => process.env.AWS_ACCESS_KEY_ID === "invalid-ambient-access" && process.env.AWS_ENDPOINT_URL === "http://127.0.0.1:1")).toBe(true);
    const handle = await call(page, "open_local", { repo_id: "source", path: source });
    await page.evaluate(({ handle, source }) => {
      window.dispatchEvent(new CustomEvent("crab:repo-opened", { detail: { handle, path: source } }));
    }, { handle, source });
    await expect(page.getByText("source", { exact: true }).first()).toBeVisible();
    await page.getByRole("button", { name: "Settings", exact: true }).click();
    await page.getByRole("button", { name: "Storage & Cache", exact: true }).click();
    const connections = page.getByRole("region", { name: "Storage connections" });
    await connections.getByRole("button", { name: "Add connection", exact: true }).click();
    await connections.getByLabel("Connection name", { exact: true }).fill("Qualification storage");
    await connections.getByLabel("Bucket", { exact: true }).fill(process.env.CRAB_SDK_TEST_S3_BUCKET!);
    await connections.getByLabel("Signing region", { exact: true }).fill(process.env.AWS_REGION!);
    await connections.getByLabel("Endpoint URL (optional)", { exact: true }).fill("http://127.0.0.1:1");
    await connections.getByLabel("Access key ID", { exact: true }).fill(process.env.AWS_ACCESS_KEY_ID!);
    await connections.getByLabel("Secret access key", { exact: true }).fill(process.env.AWS_SECRET_ACCESS_KEY!);
    await connections.getByRole("button", { name: "Test connection", exact: true }).click();
    await expect(connections.getByRole("alert")).toContainText("Cannot list this bucket", { timeout: 40_000 });
    await connections.getByLabel("Endpoint URL (optional)", { exact: true }).fill(process.env.AWS_ENDPOINT_URL!);
    await connections.getByRole("button", { name: "Test connection", exact: true }).click();
    await expect(connections.getByRole("status")).toContainText("Bucket read/list access verified", { timeout: 40_000 });
    await connections.getByRole("button", { name: "Save connection", exact: true }).click();
    await connections.getByRole("button", { name: "Use connection", exact: true }).click();
    await expect(connections.getByRole("status")).toContainText("Connection selected for this repository");
    const saved = await call(page, "storage_connections_list", { repo_id: "source" });
    const storage_connection_id = saved.selected_id;
    expect(typeof storage_connection_id).toBe("string");
    expect(saved.connections).toEqual([expect.objectContaining({ name: "Qualification storage" })]);
    expect((saved.connections as object[])[0]).not.toHaveProperty("credentials");
    const encrypted = readFileSync(path.join(root, "profile", "storage-connections.enc"));
    expect(encrypted.includes(Buffer.from(process.env.AWS_SECRET_ACCESS_KEY!))).toBe(false);
    await page.screenshot({ path: test.info().outputPath("desktop-storage-connections.png") });
    const add = await call(page, "crab_add_structured", { repo_id: "source", job_id: randomUUID(), patterns: ["data.bin"] });
    expect((add.summary as { files_staged: number }).files_staged).toBe(1);
    await call(page, "git_add_paths", { repo_id: "source", paths: ["data.bin", ".gitattributes", "crab.toml"] });
    await call(page, "git_commit", { repo_id: "source", message: "Publish native v2 fixture", sign: false });
    const push = await call(page, "crab_push_structured", { repo_id: "source", job_id: randomUUID(), remote: "origin" });
    expect((push.summary as { refs_pushed: number }).refs_pushed).toBe(1);
    expect((await call(page, "git_fetch_all", { repo_id: "source" })).status).toBe(0);
    const storage = await call(page, "storage_summary", { repo_id: "source" });
    expect((storage.metadata as { protocol: string }).protocol).toBe("capsule-v2");
    await call(page, "open_url", { repo_id: "remote", url, storage_connection_id });
    const content = await call(page, "read_bytes", { repo_id: "remote", path: "data.bin", max_bytes: bytes.length + 1 });
    expect(digest(Buffer.from(content.bytes_b64 as string, "base64"))).toBe(digest(bytes));
    await call(page, "dehydrate", { job_id: randomUUID(), cwd: source, patterns: ["data.bin"] });
    expect(readFileSync(path.join(source, "data.bin")).length).toBeLessThan(1024);
    await call(page, "hydrate", { job_id: randomUUID(), cwd: source, patterns: ["data.bin"] });
    expect(digest(readFileSync(path.join(source, "data.bin")))).toBe(digest(bytes));
    await call(page, "clone", { job_id: randomUUID(), url, dest: clone, storage_connection_id });
    await call(page, "hydrate", { job_id: randomUUID(), cwd: clone, patterns: ["data.bin"] });
    expect(digest(readFileSync(path.join(clone, "data.bin")))).toBe(digest(bytes));
    const refs = await call(page, "list_refs", { repo_id: "remote" });
    expect((refs.refs as { name: string }[]).map(ref => ref.name)).toContain("main");
    writeFileSync(path.join(source, "crab.yaml"), JSON.stringify({ stages: { report: {
      cmd: { argv: ["node", "-e", "require('node:fs').writeFileSync('report.txt', 'workflow v2')"] },
      outs: ["report.txt"],
    } } }));
    const workflow = await call(page, "workflow_get", { repo_id: "source", path: "crab.yaml" });
    await call(page, "workflow_save", { repo_id: "source", workflow });
    const run = await call(page, "workflow_run", { repo_id: "source", run_id: randomUUID(), path: "crab.yaml", stages: ["report"] });
    expect((run.summary as { succeeded: string[] }).succeeded).toContain("report");
    expect(readFileSync(path.join(source, "report.txt"), "utf8")).toBe("workflow v2");
    await call(page, "close", { repo_id: "remote" });
    await page.screenshot({ path: test.info().outputPath("desktop-v2-storage.png") });
    await application.close();
    const restarted = await desktopApp.launch({ executablePath, env: appEnv, args: [`--user-data-dir=${path.join(root, "profile")}`] });
    try {
      const restored = await restarted.firstWindow();
      await expect.poll(async () => { try { return (await call(restored, "ping", {})).pong; } catch { return undefined; } }).toBe(desktopVersion);
      await call(restored, "open_local", { repo_id: "restored", path: clone });
      expect((await call(restored, "storage_connections_list", { repo_id: "restored" })).selected_id).toBe(storage_connection_id);
      expect((await call(restored, "storage_config_verify", { repo_id: "restored" })).ok).toBe(true);
    } finally { await restarted.close(); }

  } finally {
    await application.close();
    rmSync(root, { recursive: true, force: true });
  }
});

test("a background helper exchanges reports from an isolated worktree", async () => {
  test.skip(process.platform === "win32", "Uses a POSIX CLI fixture");
  test.setTimeout(100_000);
  const root = mkdtempSync(path.join(tmpdir(), "crab-helper-"));
  const repo = path.join(root, "repo");
  const home = path.join(root, "home");
  const settings = path.join(root, "settings.json");
  const binaryPath = path.join(root, "fixture codex");
  mkdirSync(repo);
  mkdirSync(home);
  const git = (...args: string[]) => execFileSync("git", args, { cwd: repo, encoding: "utf8" });
  git("init", "--initial-branch=main");
  writeFileSync(path.join(repo, "file"), "committed");
  git("add", "file");
  git("-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false", "commit", "-m", "Initial");
  writeFileSync(path.join(repo, "file"), "dirty");
  writeFileSync(settings, JSON.stringify({ orchestratorAgentConfigs: { codex: { binaryPath }, "claude-code": { binaryPath } } }));
  writeFileSync(binaryPath, `#!/bin/sh
set -eu
if [ "$1" = "--allowedTools" ]; then
  test "$2" = "Bash(crab agent receive)"
  test "$3" = "Bash(crab agent send parent *)"
  test "$4" = "Bash(crab agent ask parent *)"
  test "$5" = "Bash(crab agent ack *)"
  test "$6" = "--verbose"
  test "$7" = "--output-format"
  test "$8" = "stream-json"
  test "$9" = "-p"
  test "$#" = 10
  test "$(cat file)" = dirty
  echo "$$" > pid
  exec sleep 60
fi
if [ "$1" = "--model" ]; then
  test "$2" = fixture
  test "$3" = exec
  test "$4" = "--json"
  test "$#" = 5
  echo "Tool requires approval"
  exit 0
fi
test "$#" = 3
test "$1" = exec
test "$2" = "--json"
case "$3" in
  *"Rejected message"*)
    if crab agent send parent ""; then exit 1; fi
    echo '{"type":"item.completed","item":{"type":"agent_message","text":"fallback answer"}}'
    echo '{"type":"turn.completed"}'
    exit 0
    ;;
  *"Follow up"*)
    test -f inbox.json
    crab agent send parent continued
    exit 0
    ;;
esac
test "$(cat file)" = committed
echo "new version" > added
git add added
git -c user.name=Test -c user.email=test@example.invalid -c commit.gpgsign=false commit -qm added
echo "$3" > file
if CRAB_DESKTOP_TOKEN=invalid crab agent --skill > denied; then exit 1; fi
test ! -s denied
crab agent context > context.json
crab agent signal blocked
crab agent send parent ready
for i in $(seq 1 300); do
  message=$(crab agent receive)
  if [ "$message" != "[]" ]; then
    echo "$message" > inbox.json
    crab agent send parent complete
    exit 0
  fi
  sleep 0.2
done
exit 1
`, { mode: 0o755 });
  const application = await desktopApp.launch({
    executablePath: packagedExecutable(), args: ["--user-data-dir=" + path.join(root, "profile")],
    env: { ...process.env, HOME: home, USERPROFILE: home, CRAB_DESKTOP_SETTINGS_PATH: settings, CRAB_PTY_MODE: "auto",
      CRAB_CACHE_DIR: path.join(root, "cache") },
  });
  try {
    const page = await application.firstWindow();
    page.on("pageerror", error => console.error(error.message));
    await page.getByRole("button", { name: "Skip", exact: true }).click();
    await page.getByRole("button", { name: "No thanks", exact: true }).click();
    await expectDaemonReady(page);
    const handle = await call(page, "open_local", { repo_id: "helper", path: repo });
    await page.evaluate(detail => window.dispatchEvent(new CustomEvent("crab:repo-opened", { detail })), { handle, path: repo });
    await page.getByRole("navigation", { name: "Primary" }).getByRole("button", { name: "Terminal", exact: true }).click();
    const terminal = page.locator("textarea[aria-label='Terminal input']:visible").first();
    async function command(args: string, result: string) {
      await expect(page.getByRole("dialog")).toHaveCount(0);
      await terminal.focus();
      await expect(terminal).toBeFocused();
      await page.keyboard.type("crab agent " + args + " > " + result + " 2>err || cp err " + result);
      await page.keyboard.press("Enter");
    }
    async function read(result: string) {
      const file = path.join(repo, result);
      await expect.poll(() => existsSync(file) && readFileSync(file, "utf8").trim(), { timeout: 12000 }).toBeTruthy();
      const output = readFileSync(file, "utf8");
      expect(output).toMatch(/^[{\[0-9]/);
      return JSON.parse(output);
    }
    await terminal.focus();
    await page.keyboard.type("printf '\\033]7501;state=blocked:msg=UGVybWlzc2lvbg==\\007'; read answer; printf '\\033]7501;state=clear\\007'");
    await page.keyboard.press("Enter");
    await expect(page.getByText("Needs input · Permission", { exact: true }).first()).toBeVisible();
    await page.keyboard.press("Enter");
    await expect(page.getByText("Needs input · Permission", { exact: true })).toHaveCount(0);
    await command("--skill", "guide");
    await expect.poll(() => existsSync(path.join(repo, "guide")) && readFileSync(path.join(repo, "guide"), "utf8"))
      .toContain("crab agent run --bg");
    await command("context", "parent-context");
    expect(await read("parent-context")).toEqual({ root: repo, cwd: repo });
    await command("run --bg --name audit codex 'Inspect $(touch unsafe)'", "job");
    const dialog = page.getByRole("alertdialog");
    await expect(dialog).toContainText("Inspect $(touch unsafe)");
    await dialog.getByRole("button", { name: "Confirm" }).click();
    const job = await read("job");
    expect(job, job.message).toMatchObject({ state: "running", name: "audit" });
    await expect(page.locator('[data-program-state="blocked"]')).toHaveText("Needs input");
    await expect(page.getByRole("button", { name: "Agent runs 1 unread" })).toBeVisible();
    const attentionButton = page.getByRole("button", { name: "Terminal", exact: true }).filter({ hasText: "Needs input" });
    await expect(attentionButton).toBeVisible();
    const notification = page.locator("[data-sonner-toast]").filter({ hasText: "Needs input · audit" });
    await expect(notification).toHaveCount(1);
    await notification.getByRole("button", { name: "Open task" }).click();
    await expect(page.getByRole("navigation", { name: "Agent task" })).toContainText("audit");
    await page.locator('[data-tab-id]').first().click();
    await attentionButton.click();
    await expect(page.locator('[data-tab-id]').filter({ hasText: "audit" })).toBeVisible();
    await page.locator('[data-tab-id]').first().click();
    await command("wait --attention --timeout 2", "attention");
    expect(await read("attention")).toMatchObject({ reason: "attention", jobs: [{ activity: "blocked", unread: 1 }] });
    await command("tree", "tree");
    expect(await read("tree")).toMatchObject({ children: [{ name: "audit", runId: job.runId }] });
    await command("attention --json", "alerts");
    expect(await read("alerts")).toMatchObject([{ name: "audit", activity: "blocked" }]);
    await page.getByRole("button", { name: "Toggle agent navigator" }).click();
    const rail = page.getByRole("complementary", { name: "Agent navigator" });
    await expect(rail.getByRole("button", { name: "Collapse tasks" })).toBeDisabled();
    await expect(rail).toContainText("Needs input");
    const peekTask = rail.getByRole("button", { name: "Peek at audit" });
    const reviewTask = rail.getByRole("button", { name: "Review audit" });
    for (const action of [peekTask, reviewTask]) {
      await expect(action.locator("svg")).toHaveCSS("width", "14px");
      const target = await action.boundingBox();
      expect(Math.min(target!.width, target!.height)).toBeGreaterThanOrEqual(24);
    }
    await page.screenshot({ path: test.info().outputPath("navigator.png") });
    await peekTask.focus();
    await expect(peekTask.locator("..")).toHaveCSS("opacity", "1");
    await rail.screenshot({ path: test.info().outputPath("task-actions.png") });
    await peekTask.click();
    await expect(page.getByRole("button", { name: "Pin in split" })).toBeVisible();
    await page.keyboard.press("Escape");
    await reviewTask.click();
    const changes = page.getByRole("complementary", { name: "Agent changes" });
    await expect(changes).toContainText(job.branch);
    await expect(changes).toContainText("added");
    await expect(page.getByRole("region", { name: "Agent diff" })).toBeVisible();
    await changes.getByRole("button", { name: "Hide agent changes" }).click();
    await expect(changes).toBeHidden();
    await page.getByRole("button", { name: "Back to parent terminal" }).click();
    await command("peek audit", "peek");
    expect(await read("peek")).toEqual({ opened: job.runId });
    await expect(page.getByRole("dialog", { name: /audit/ })).toContainText("Pin in split");
    await page.keyboard.press("Escape");
    await page.keyboard.press("Meta+Shift+j");
    const breadcrumb = page.getByRole("navigation", { name: "Agent task" });
    await expect(breadcrumb).toContainText("audit");
    await page.keyboard.press("Meta+Shift+ArrowUp");
    await expect(breadcrumb).toBeHidden();
    await page.getByRole("button", { name: "Toggle agent navigator" }).click();
    await command("status audit", "running");
    expect(await read("running")).toMatchObject({ activity: "blocked", state: "running" });
    await command("wait audit", "ready");
    expect(await read("ready")).toEqual({ from: "audit", text: "ready" });
    await expect(page.getByRole("button", { name: "Agent runs", exact: true })).toBeVisible();
    expect(git("worktree", "list", "--porcelain")).toContain("branch refs/heads/" + job.branch);
    expect(readFileSync(path.join(job.cwd, "file"), "utf8")).toContain("Inspect $(touch unsafe)");
    expect(existsSync(path.join(job.cwd, "unsafe"))).toBe(false);
    expect(readFileSync(path.join(repo, "file"), "utf8")).toBe("dirty");
    expect(JSON.parse(readFileSync(path.join(job.cwd, "context.json"), "utf8"))).toEqual({ root: job.cwd, cwd: job.cwd });
    await command("changes audit", "files");
    expect(await read("files")).toMatchObject({
      base: git("rev-parse", "HEAD").trim(),
      working: expect.arrayContaining([expect.objectContaining({ path: "file" })]),
      committed: [expect.objectContaining({ path: "added" })],
    });
    await command("review audit", "review");
    expect(await read("review")).toEqual({ opened: job.runId });
    const review = page.getByRole("dialog", { name: /audit/ });
    await expect(review).toContainText("Checks unverified");
    await review.getByRole("button", { name: "file", exact: true }).click();
    await expect(review.locator("diffs-container")).toContainText("Inspect");
    await review.getByRole("button", { name: "added", exact: true }).click();
    await expect(review.locator("diffs-container")).toContainText("new version");
    const details = review.getByText("Run details", { exact: true });
    await expect(review.getByText(job.cwd, { exact: true })).toBeHidden();
    await details.click();
    await expect(review.getByText(job.cwd, { exact: true })).toBeVisible();
    await details.click();
    await review.screenshot({ path: test.info().outputPath("task-diff.png") });
    await page.setViewportSize({ width: 840, height: 620 });
    await expect.poll(() => review.evaluate(node => node.scrollWidth <= node.clientWidth)).toBe(true);
    const revisions = review.locator("code[title]").filter({ hasText: /^[0-9a-f]{8}$/ });
    await expect(revisions).toHaveCount(2);
    await expect(revisions.first()).toHaveAttribute("title", git("rev-parse", "HEAD").trim());
    await review.screenshot({ path: test.info().outputPath("task-diff-narrow.png") });
    await page.setViewportSize({ width: 1280, height: 820 });
    await review.getByRole("button", { name: "Close", exact: true }).click();
    await command("send audit 'finish now'", "sent");
    expect(await read("sent")).toEqual({ queued: true });
    await command("wait audit", "reply");
    expect(await read("reply")).toEqual({ from: "audit", text: "complete" });
    expect(JSON.parse(readFileSync(path.join(job.cwd, "inbox.json"), "utf8"))).toEqual([{ from: "parent", text: "finish now" }]);
    await command("wait audit", "status");
    expect(await read("status")).toMatchObject({ state: "exited", exitCode: 0 });
    await expect(page.locator('[data-program-state="done"]')).toBeVisible();

    await command("review audit --summary", "readiness");
    expect(await read("readiness")).toMatchObject({ runId: job.runId, checks: { status: "unverified" } });
    await page.keyboard.press("Meta+Shift+f");
    const search = page.getByRole("searchbox", { name: "Search agent runs" });
    await search.fill(job.branch);
    await search.press("Enter");
    await expect(breadcrumb).toBeVisible();
    await breadcrumb.getByRole("button", { name: "Back to parent terminal" }).click();
    await command("focus parent", "parent-focus");
    expect(await read("parent-focus")).toEqual({ opened: "parent" });
    await command("worktree open audit", "visit");
    expect(await read("visit")).toEqual({ opened: job.runId });
    await page.getByRole("button", { name: "Back to audit" }).click();
    await expect(breadcrumb).toBeVisible();
    await breadcrumb.getByRole("button", { name: "Back to parent terminal" }).click();
    await command("focus audit", "focus");
    expect(await read("focus")).toEqual({ opened: job.runId });
    await expect(breadcrumb).toBeVisible();
    await breadcrumb.getByRole("button", { name: "Back to parent terminal" }).click();
    await command("run --bg --name monitor --shared claude 'Check uncommitted files'", "shared");
    await expect(dialog).toContainText("including local changes");
    await dialog.getByRole("button", { name: "Confirm" }).click();
    expect(await read("shared")).toMatchObject({ state: "running", cwd: repo });
    const pid = await read("pid");
    const parentTab = page.locator("[data-tab-id]:visible").first();
    await parentTab.hover();
    await parentTab.getByRole("button", { name: "Close terminal" }).click();
    await expect(dialog).toContainText("stops their running agents");
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await command("stop monitor", "stopping");
    expect(await read("stopping")).toEqual({ stopping: "monitor" });
    await command("wait monitor", "stopped");
    expect(await read("stopped")).toMatchObject({ state: "exited", exitCode: expect.any(Number) });
    expect(() => process.kill(pid, 0)).toThrow();
    await expect(page.locator('[data-program-state="error"]')).toBeVisible();

    await command("run --bg --name quiet --shared --model fixture codex 'Check file'", "quiet");
    await expect(dialog).toContainText("Codex (fixture)");
    await dialog.getByRole("button", { name: "Confirm" }).click();
    await read("quiet");
    await command("wait quiet", "quiet-status");
    expect(await read("quiet-status")).toMatchObject({ exitCode: 0, reported: false });
    await expect(page.locator('[data-program-state="unreported"]')).toHaveText("No report");

    await command("run --bg --name rejected --shared codex 'Rejected message'", "rejected");
    await dialog.getByRole("button", { name: "Confirm" }).click();
    await read("rejected");
    await expect(page.locator('[data-program-state="messagingFailed"]')).toHaveText("Messaging failed");
    await command("status rejected", "rejected-status");
    expect(await read("rejected-status")).toMatchObject({ exitCode: 0, reported: true, messagingFailed: true });
    await command("receive", "fallback");
    expect(await read("fallback")).toEqual([{ from: "rejected", text: "fallback answer" }]);

    rmSync(path.join(repo, "pid"));
    await command("run --bg --name busy --shared claude 'Monitor files'", "busy");
    await dialog.getByRole("button", { name: "Confirm" }).click();
    expect(await read("busy")).toMatchObject({ state: "running" });
    const running = await read("pid");
    await page.keyboard.press("Control+Backquote");
    await expect(terminal).toBeHidden();
    expect(() => process.kill(running, 0)).not.toThrow();
    await page.keyboard.press("Control+Backquote");
    await expect(terminal).toBeVisible();
    await page.reload();
    await expect.poll(() => {
      try { process.kill(running, 0); return true; }
      catch (error) {
        if ((error as NodeJS.ErrnoException).code !== "ESRCH") throw error;
        return false;
      }
    }).toBe(false);
    await expect(terminal).toBeVisible();
    await expect(page.getByText("busy", { exact: true })).toHaveCount(0);
    await page.getByRole("button", { name: "Agent runs" }).click();
    await page.getByRole("button", { name: "Review changes for audit" }).click();
    await expect(review.getByRole("button", { name: "added", exact: true })).toBeVisible();
    await review.getByRole("button", { name: "Close", exact: true }).click();
    await command("history", "retained");
    expect(await read("retained")).toEqual([expect.objectContaining({ runId: job.runId, exitCode: 0, reported: true })]);
    await command("continue " + job.runId + " 'Follow up'", "continued");
    await expect(dialog).toContainText("Existing worktree");
    await dialog.getByRole("button", { name: "Confirm" }).click();
    expect(await read("continued")).toMatchObject({ cwd: job.cwd, branch: job.branch, base: job.base });
    await command("wait audit", "follow-up");
    expect(await read("follow-up")).toEqual({ from: "audit", text: "continued" });
    await expect(page.locator('[data-program-state="done"]')).toBeVisible();
    await page.reload();
    await expect(terminal).toBeVisible();
    await page.getByRole("button", { name: "Agent runs" }).click();
    await page.getByRole("button", { name: "Continue audit" }).click();
    const task = page.getByRole("dialog", { name: /New task for audit/ });
    await task.getByRole("textbox").fill("Follow up from Desktop");
    await task.getByRole("button", { name: "OK" }).click();
    await expect(dialog).toContainText(job.cwd);
    await dialog.getByRole("button", { name: "Confirm" }).click();
    await expect(page.locator('[data-program-state="done"]')).toBeVisible();
    await command("receive", "ui-report");
    expect(await read("ui-report")).toEqual([{ from: "audit", text: "continued" }]);
    expect(readFileSync(path.join(repo, "file"), "utf8")).toBe("dirty");
  } finally {
    try { await closeFixtureTerminals(application, repo); }
    finally { await application.close(); }
    await closeFixtureDaemon(path.join(root, "profile"));
    rmSync(root, { recursive: true, force: true });
  }
});

test("reviews both sides of a partially staged file and inspects mixed pointer storage", async () => {
  test.setTimeout(90_000);
  const root = mkdtempSync(path.join(tmpdir(), "desktop-review-"));
  const repo = path.join(root, "repo");
  mkdirSync(repo);
  const git = (...args: string[]) => execFileSync("git", args, { cwd: repo, encoding: "utf8" });
  const write = (name: string, text: string) => writeFileSync(path.join(repo, name), text);
  const pointer = (digit: string) => `version https://crab.build/spec/v1\nfile-hash ${digit.repeat(64)}\nsize 512\n`;
  git("init", "--initial-branch=main");
  write("weights.bin", pointer("a"));
  write("image.dat", `version https://git-lfs.github.com/spec/v1\noid sha256:${"b".repeat(64)}\nsize 4096\n`);
  write("review.txt", "base\n");
  write("extra.txt", "base\n");
  git("add", ".");
  git("config", "user.name", "Desktop");
  git("config", "user.email", "test@example.invalid");
  git("config", "commit.gpgsign", "false");
  git("commit", "-m", "Review fixture");
  write("review.txt", "index edit\n");
  git("add", "review.txt");
  write("review.txt", "worktree edit\n");
  write("extra.txt", "another edit\n");

  const application = await desktopApp.launch({
    executablePath: packagedExecutable(), args: [`--user-data-dir=${path.join(root, "profile")}`],
    env: { ...process.env, HOME: root, USERPROFILE: root, CRAB_CACHE_DIR: path.join(root, "cache"), CRAB_PTY_MODE: "in-process" },
  });
  try {
    const page = await application.firstWindow();
    const button = (name: string) => page.getByRole("button", { name, exact: true });
    const radio = (name: string) => page.getByRole("radio", { name, exact: true });
    await button("Skip").click();
    await button("No thanks").click();
    await expect.poll(async () => (await call(page, "ping", {})).pong).toBe(desktopVersion);
    const handle = await call(page, "open_local", { repo_id: "review", path: repo });
    await page.evaluate(detail => window.dispatchEvent(new CustomEvent("crab:repo-opened", { detail })), { handle, path: repo });
    const primary = page.getByRole("navigation", { name: "Primary", exact: true });
    await primary.getByRole("button", { name: "Large Files", exact: true }).click();
    await button("Storage Map").click();
    await expect(page.getByText("Crab / Xet", { exact: true }).first()).toBeVisible();
    await expect(page.getByText("Git LFS", { exact: true }).first()).toBeVisible();
    await button("Hydrate").click();
    await radio("Custom").click();
    await radio("Git LFS").click();
    await expect(page.getByText("image.dat", { exact: true }).first()).toBeVisible();
    await expect(page.getByText("weights.bin", { exact: true })).toHaveCount(0);

    await button("Select visible").click();
    await radio("Crab / Xet").click();
    await expect(page.getByText(/Includes hidden selections/)).toBeVisible();
    await button("Clear all").click();
    await expect(page.getByText(/Includes hidden selections/)).toHaveCount(0);

    write("weights.bin", pointer("c"));
    await primary.getByRole("button", { name: "Git", exact: true }).click();
    const review = button("Review staged review.txt");
    await review.click();
    await expect(button("Unstage hunk")).toBeEnabled();
    await expect(page.getByText("index edit", { exact: true })).toBeVisible();
    await page.screenshot({ path: test.info().outputPath("review-staged.png") });
    await expect(button("Stage hunk")).toBeDisabled();
    await radio("Unstaged").click();
    await expect(button("Stage hunk")).toBeEnabled();
    await expect(button("Unstage hunk")).toBeDisabled();
    await expect(page.getByText("worktree edit", { exact: true })).toBeVisible();
    await page.getByText("extra.txt", { exact: true }).first().click();
    await button("Review unstaged review.txt").click({ modifiers: ["Shift"] });
    const subject = page.getByLabel("Commit subject", { exact: true });
    await subject.pressSequentially("Review status!");
    await subject.press("Backspace");
    await expect(subject).toHaveValue("Review status");
    expect(git("diff", "--cached", "--name-only")).toBe("review.txt\n");
    await review.click();
    await button("Unstage hunk").click();
    await expect.poll(() => git("show", ":review.txt")).toBe("base\n");
    expect(readFileSync(path.join(repo, "review.txt"), "utf8")).toBe("worktree edit\n");
    await page.getByText("weights.bin", { exact: true }).first().click();
    await expect(page.getByRole("region", { name: "Crab pointer staging for weights.bin" })).toBeVisible();
    await expect(button("Stage hunk")).toHaveCount(0);
    await button("Stage entire pointer change").click();
    await expect.poll(() => git("show", ":weights.bin")).toBe(pointer("c"));

    const notebook = (source: string) => JSON.stringify({
      cells: [{ cell_type: "code", source, outputs: [{ text: "result" }], execution_count: 1 }],
    });
    write("first.ipynb", notebook("first"));
    write("second.ipynb", notebook("second"));
    git("add", "first.ipynb", "second.ipynb");
    write("second.ipynb", notebook("unstaged"));
    await button("Refresh").click();
    await expect(button("Review unstaged second.ipynb")).toBeVisible();
    await button("Strip notebook outputs").click();
    await expect(page.getByRole("alert").filter({ hasText: "unstaged edits" })).toBeVisible();
    await expect(button("Commit staged changes")).toBeDisabled();
    expect(git("show", ":second.ipynb")).toBe(notebook("second"));
    await button("Review unstaged second.ipynb").hover();
    await button("Stage second.ipynb").click();
    await expect(button("Commit staged changes")).toBeEnabled();
    await button("Commit staged changes").click();
    await expect.poll(() => git("log", "-1", "--format=%s").trim()).toBe("Review status");
    for (const [file, source] of [["first.ipynb", "first"], ["second.ipynb", "unstaged"]]) {
      expect(JSON.parse(git("show", `HEAD:${file}`)).cells[0]).toMatchObject({ source, outputs: [] });
      expect(readFileSync(path.join(repo, file), "utf8")).toBe(notebook(source));
    }
  } finally {
    await application.close();
    await closeFixtureDaemon(path.join(root, "profile"));
    rmSync(root, { recursive: true, force: true });
  }
});
