import assert from "node:assert/strict";
import { execFileSync, spawn, spawnSync } from "node:child_process";
import { once } from "node:events";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import test from "node:test";
import { ClassicLevel } from "classic-level";
import { expect, webkit } from "@playwright/test";

function samplePdf() {
  const drawing = "0 0 1 rg 0 0 100 100 re f\n";
  const objects = [
    "<< /Type /Catalog /Pages 2 0 R >>",
    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << >> /Contents 4 0 R >>",
    "<< /Length " + drawing.length + " >>\nstream\n" + drawing + "endstream",
  ];
  let pdf = "%PDF-1.4\n";
  let xref = "xref\n0 5\n0000000000 65535 f \n";
  for (const [index, body] of objects.entries()) {
    xref += String(pdf.length).padStart(10, "0") + " 00000 n \n";
    pdf += (index + 1) + " 0 obj\n" + body + "\nendobj\n";
  }
  return pdf + xref + "trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n" + pdf.length + "\n%%EOF\n";
}

async function launch(t) {
  const platform = { darwin: "mac", win32: "win", linux: "linux" }[process.platform];
  const extension = platform === "win" ? ".exe" : "";
  const output = path.resolve("release/native-shell", platform + "-" + process.arch);
  const resources = path.join(output, platform === "mac" ? "Crab.app/Contents/Resources" : "resources");
  const executable = path.join(output, platform === "mac" ? "Crab.app/Contents/MacOS/Crab" : "Crab" + extension);
  const root = mkdtempSync(path.join(tmpdir(), "crab-shell-"));
  let browser;
  let service;
  let exit;
  t.after(async () => {
    try {
      await browser?.close();
      if (!service) return;
      service.stdin.end();
      const kill = setTimeout(() => service.kill("SIGKILL"), 15_000);
      try { assert.equal((await exit)[0], 0); } finally { clearTimeout(kill); }
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
  const repo = path.join(root, "repo");
  const profile = path.join(root, ".crab", "desktop", "native");
  mkdirSync(repo);
  mkdirSync(profile, { recursive: true });
  const base = platform === "mac" ? path.join(root, "Library", "Application Support") : root;
  const db = new ClassicLevel(path.join(base, "Crab", "Local Storage", "leveldb"), { valueEncoding: "buffer" });
  try {
    await db.put("_file://\x00\x01crab.termNotifications", Buffer.from('\x01{"durationThresholdMs":50}'));
    await db.put("_file://\x00\x01crab.termScrollbar", Buffer.from("\x01native"));
    await db.put("_file://\x00\x01crab.termFont", Buffer.from('\x01{"letterSpacing":2}'));
  } finally { await db.close(); }
  writeFileSync(path.join(profile, "../ssh-profiles.json"), JSON.stringify([
    { id: "work", label: "Work", host: "example.invalid", username: "test", authMethod: { type: "agent" } },
  ]));
  const agentSettings = path.join(root, "cli-settings.json");
  if (platform !== "win") {
    // Owned local CLI executables keep both sessions alive until addressed.
    const configs = {};
    for (const id of ["claude-code", "codex"]) {
      const binaryPath = path.join(root, id);
      writeFileSync(binaryPath, '#!/bin/sh\npwd > started.txt\nread -r line\nprintf "%s\\n" "$line" > finished.txt\n', { mode: 0o755 });
      configs[id] = { binaryPath };
    }
    writeFileSync(agentSettings, JSON.stringify({ orchestratorAgentConfigs: configs }));
  }
  const env = {
    ...process.env, CRAB_DESKTOP_SETTINGS_PATH: agentSettings, APPDATA: root, XDG_CONFIG_HOME: root, HOME: root, USERPROFILE: root, CRAB_CACHE_DIR: path.join(root, "cache"),
    GIT_CONFIG_GLOBAL: path.join(root, "gitconfig"), GIT_CONFIG_NOSYSTEM: "1", CRAB_PTY_MODE: "in-process",
  };
  const git = (...args) => execFileSync(path.join(resources, "agent/git/bin/git" + extension), args,
    { env, cwd: repo, encoding: "utf8" }).trim();
  git("init", "-q", "-b", "main");
  writeFileSync(path.join(repo, "example.txt"), "Hello Crab");
  // One second of silent PCM, mono 8-bit at 8 kHz.
  const wav = Buffer.alloc(8044, 128);
  Buffer.from("52494646641f000057415645666d74201000000001000100401f0000401f00000100080064617461401f0000", "hex").copy(wav);
  writeFileSync(path.join(repo, "audio.wav"), wav);
  writeFileSync(path.join(repo, "sample.pdf"), samplePdf());
  git("add", ".");
  git("-c", "user.name=Crab", "-c", "user.email=crab@example.invalid", "commit", "-qm", "Initial");

  const remote = path.join(root, "upstream.git");
  git("clone", "--bare", "-q", repo, remote);
  git("remote", "add", "origin", remote);
  git("config", "branch.main.remote", "origin");
  git("config", "branch.main.merge", "refs/heads/main");
  const identity = ["-c", "user.name=Crab", "-c", "user.email=crab@example.invalid"];
  const incoming = git("-C", remote, ...identity, "commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "Incoming");
  git("-C", remote, "update-ref", "refs/heads/main", incoming);

  service = spawn(path.join(resources, "node" + extension), [
    path.join(resources, "dist-services/main.cjs"), executable, profile,
  ], { cwd: resources, env, stdio: ["pipe", "pipe", "inherit"] });
  exit = once(service, "exit");
  let url = "";
  for await (const chunk of service.stdout) {
    url += chunk;
    if (url.includes("\n")) break;
  }
  assert.ok(url.startsWith("http://127.0.0.1:"));
  browser = await webkit.launch();
  const context = await browser.newContext();
  const page = await context.newPage();
  page.on("pageerror", error => console.error(error.message));
  await page.addInitScript(() => {
    window.crabPauseHydration = false;
    window.shellMessages = [];
    window.nsh = { postMessage(message) {
      if (!message.startsWith("titlebar:")) window.shellMessages.push(message);
      if (message.startsWith("titlebar:")) window.dragEdges = message.slice(9).split(",").map(Number);
    } };
  });
  await page.goto(url.trim());
  await page.getByRole("button", { name: "Skip", exact: true }).click();
  await page.getByRole("button", { name: "No thanks", exact: true }).click();
  await page.getByRole("button", { name: "Open Repository", exact: true }).first().waitFor();
  async function detached() {
    const message = await page.evaluate(() => window.shellMessages.findLast(item => item.startsWith("detach:")));
    assert.ok(message);
    const [key] = JSON.parse(message.slice(7));
    const child = await context.newPage();
    child.on("pageerror", error => console.error(error.message));
    await child.goto(new URL("/" + key, url.trim()).href);
    return child;
  }
  return { page, root, repo, git, identity, profile, resources, extension, remote, incoming, env, detached };
}

test("packaged WebKit renderer uses local Git, media and the terminal", { timeout: 90_000 }, async t => {
  const { page, root, repo, git, identity, profile, resources, extension, remote, incoming, env } = await launch(t);
  await page.evaluate(() => {
    window.rpcLog = [];
    const original = window.crab.rpc;
    window.crab.rpc = async (method, params) => {
      const started = Date.now();
      const entry = [method, "pending", 0];
      window.rpcLog.push(entry);
      try {
        const value = await original.call(window.crab, method, params);
        entry[1] = "ok";
        return value;
      } catch (error) {
        entry[1] = "error " + String(error?.message ?? error).slice(0, 300);
        throw error;
      } finally {
        entry[2] = Date.now() - started;
      }
    };
    window.rpcWrapped = window.crab.rpc !== original;
  });
  console.log("DIAG wrapped=" + await page.evaluate(() => window.rpcWrapped));
  try {
  const platform = process.platform === "win32" ? "win" : process.platform;
  assert.equal(await page.evaluate(() => localStorage.getItem("crab.termScrollbar")), "native");
  assert.deepEqual(await page.evaluate(async () => (await window.crab.ssh.listProfiles()).map(p => p.id)), ["work"]);
  writeFileSync(path.join(profile, "activate"), "");
  await expect.poll(() => page.evaluate(() => window.shellMessages.includes("focus"))).toBe(true);
  const result = await page.evaluate(async path => {
    const repo_id = "smoke";
    const handle = await window.crab.rpc("open_local", { repo_id, path });
    window.dispatchEvent(new CustomEvent("crab:repo-opened", { detail: { handle, path } }));
    const media = await window.crab.rpc("media_open", { repo_id, path: "audio.wav", native_session_id: handle.native_session_id });
    const response = await fetch(media.url, { headers: { Range: "bytes=0-3" } });
    const bytes = await response.text();
    await window.crab.rpc("media_close", { repo_id, media_id: media.media_id });
    return [response.status, bytes, (await fetch(media.url)).status];
  }, repo);
  assert.deepEqual(result, [206, "RIFF", 410]);
  const sample = page.locator('[role="treeitem"][data-item-path="sample.pdf"]').first();
  await sample.click({ button: "right" });
  const reveal = page.getByText("Reveal in File Manager", { exact: true });
  await reveal.click();
  await expect.poll(() => page.evaluate(() => window.shellMessages.find(m => m.startsWith("reveal:"))))
    .toBe("reveal:" + repo + "/sample.pdf");
  await sample.click();
  const pdf = page.getByLabel("sample.pdf page 1");
  await expect(pdf).toBeVisible({ timeout: 15000 });
  await expect.poll(() => pdf.evaluate(canvas =>
    Array.from(canvas.getContext("2d").getImageData(5, 5, 1, 1).data))).toEqual([0, 0, 255, 255]);
  await page.getByRole("button", { name: "sample.pdf", exact: true }).click({ button: "right" });
  await reveal.click();
  await expect.poll(() => page.evaluate(() => window.shellMessages.filter(m => m.startsWith("reveal:")).length)).toBe(2);
  await page.locator('[role="treeitem"][data-item-path="example.txt"]').first().click();
  await expect(page.getByText("Hello Crab", { exact: false }).first()).toBeVisible();
  // Exercise left and right window controls, then full screen with no insets.
  for (const [width, left, right] of [[1024, 84, 0], [540, 0, 144], [1280, 0, 0]]) {
    await page.setViewportSize({ width, height: 820 });
    await page.evaluate(([left, right]) => {
      document.documentElement.style.setProperty("--caption-left", left + "px");
      document.documentElement.style.setProperty("--caption-right", right + "px");
    }, [left, right]);
    await expect.poll(() => page.evaluate(([left, right]) => {
      const rect = label => document.querySelector(`header [aria-label="${label}"]`).getBoundingClientRect();
      const repo = rect("Repository overview");
      const [a, b, c, d] = window.dragEdges;
      return rect("Go back").left >= left && rect("Go forward").right <= a && a < b &&
        Math.round(repo.left) === b && Math.round(repo.right) === c && c < d &&
        d <= rect("Activity").left && rect("Terminal options").right <= innerWidth - right;
    }, [left, right])).toBe(true);
  }
  await page.getByRole("banner").getByRole("button", { name: "Terminal", exact: true }).click();
  const terminalPage = page.getByLabel("Terminal page", { exact: true });
  await expect(terminalPage).toBeVisible();
  const screen = terminalPage.locator("canvas").first();
  await expect(screen).toBeVisible({ timeout: 15000 });
  await expect(terminalPage.getByLabel("Terminal scrollback").first()).toBeVisible();
  await screen.click();
  await page.keyboard.type("echo ghostty > ghostty-proof.txt");
  await page.keyboard.press("Enter");
  await expect.poll(() => git("ls-files", "--others", "--", "ghostty-proof.txt")).toBe("ghostty-proof.txt");
  if (platform !== "win") {
    const scroll = terminalPage.getByLabel("Terminal scrollback").first();
    await page.keyboard.type("seq 1 150");
    await page.keyboard.press("Enter");
    await expect.poll(() => scroll.evaluate(bar => bar.scrollTop)).toBeGreaterThan(0);
    // Exercise the real PTY even on runners without shell integration installed.
    await page.evaluate(() => { window.shellMessages.length = 0; });
    await page.keyboard.type("printf '\\033]133;B\\007\\033]133;C\\007'; sleep 2; printf '\\033]133;D;0\\007'");
    await page.keyboard.press("Enter");
    await page.getByRole("navigation", { name: "Primary", exact: true }).getByRole("button", { name: "Files", exact: true }).click();
    await expect(terminalPage).toBeHidden();
    const message = await page.waitForFunction(() => window.shellMessages.find(m => m.startsWith("notify:")), null, { timeout: 10_000 });
    const [id, title] = JSON.parse((await message.jsonValue()).slice(7));
    assert.equal(title, "Command completed");
    await page.evaluate(detail => window.dispatchEvent(new CustomEvent("crab:term-activate-tab", { detail })), id);
    await expect(terminalPage).toBeVisible();
  }
  const agents = await page.evaluate(async () => (await window.crab.termAgentList()).map(agent => agent.binary));
  assert.ok(agents.includes("claude") && agents.includes("codex"));
  const action = detail => page.evaluate(value => window.dispatchEvent(new CustomEvent("crab:launcher", { detail: value })), detail);
  const items = () => page.evaluate(() => JSON.parse(window.shellMessages.filter(m => m.startsWith("catalog:")).at(-1).slice(8))[1]);
  await page.getByRole("button", { name: "Crab Mini", exact: true }).click();
  assert.ok(await page.evaluate(() => window.shellMessages.includes("mini")));
  await action("mini-open");
  if (platform !== "win") {
    await expect.poll(async () => (await items()).some(([id]) => id === "preset:builtin-codex")).toBe(true);
  }
  const search = async (query, id) => {
    await action("search:" + query);
    await expect.poll(() => page.evaluate(([query, id]) => {
      const message = window.shellMessages.filter(m => m.startsWith("results:")).at(-1);
      if (!message) return false;
      const [needle, rows] = JSON.parse(message.slice(8));
      return needle === query && rows.some(row => row[0] === id);
    }, [query, id])).toBe(true);
  };
  await search("initial", "commit:" + git("rev-parse", "HEAD"));
  await search("main", "branch:main");
  await search("EXAMPLE", "file:example.txt");
  await action("file:example.txt");
  await action("mini-close");
  await expect(terminalPage).toBeHidden();
  await expect(page.getByText("Hello Crab", { exact: false }).first()).toBeVisible();
  await action("git.fetch");
  await expect.poll(() => git("for-each-ref", "--format=%(objectname)", "refs/remotes/origin/main")).toBe(incoming);
  assert.notEqual(git("rev-parse", "HEAD"), incoming);
  const confirm = page.getByRole("alertdialog").getByRole("button", { name: "Confirm" });
  await action("git.pull");
  await confirm.click({ timeout: 5000 });
  await expect.poll(() => git("rev-parse", "HEAD")).toBe(incoming);
  git(...identity, "commit", "--allow-empty", "-qm", "Outgoing");
  await action("git.push");
  await expect(page.getByRole("alertdialog")).toContainText("Outgoing");
  await page.getByRole("alertdialog").getByRole("button", { name: "Cancel" }).click({ timeout: 5000 });
  assert.equal(git("-C", remote, "rev-parse", "main"), incoming);
  await action("git.push");
  await confirm.click({ timeout: 5000 });
  await expect.poll(() => git("-C", remote, "rev-parse", "main")).toBe(git("rev-parse", "HEAD"));
  git("branch", "review-checkout", incoming);
  await action("branch:review-checkout");
  await page.getByRole("button", { name: "Checkout", exact: true }).first().click({ timeout: 8000 });
  await expect(page.getByRole("alertdialog")).toContainText("Check out review-checkout");
  await page.getByRole("alertdialog").getByRole("button", { name: "Cancel" }).click();
  assert.equal(git("branch", "--show-current"), "main");
  await page.getByRole("button", { name: "Checkout", exact: true }).first().click({ timeout: 5000 });
  await confirm.click({ timeout: 5000 });
  await expect.poll(() => git("branch", "--show-current")).toBe("review-checkout");
  await action("branch:main");
  await page.getByRole("button", { name: "Checkout", exact: true }).first().click({ timeout: 5000 });
  await confirm.click({ timeout: 5000 });
  await expect.poll(() => git("branch", "--show-current")).toBe("main");
  await action("view:explorer");
  await action("quick");
  await expect(terminalPage).toBeVisible();
  await expect(page.getByRole("navigation", { name: "Primary", exact: true })).toBeHidden();
  await screen.click();
  await page.keyboard.type("echo quick > quick.txt");
  await page.keyboard.press("Enter");
  await expect.poll(() => existsSync(path.join(repo, "quick.txt"))).toBe(true);
  const originalTabs = (await items()).filter(([id]) => id.startsWith("tab:"));
  assert.ok(originalTabs.length);
  await action("quick");
  await expect(terminalPage).toBeHidden();
  assert.deepEqual(await page.evaluate(() => window.shellMessages.filter(m => ["compact", "dismiss"].includes(m))), ["compact", "dismiss"]);
  await action("quick");
  await expect(terminalPage).toBeVisible();
  assert.deepEqual((await items()).filter(([id]) => id.startsWith("tab:")).map(([id]) => id), originalTabs.map(([id]) => id));
  await page.getByRole("button", { name: "Restore workspace" }).click();
  await expect(terminalPage).toBeHidden();
  const id = await page.evaluate(async cwd => {
    const terminal = await window.crab.termSpawn({ cwd, sessionType: "in-process" });
    await window.crab.termWrite(terminal.id, "echo working > shell-proof.txt\r");
    return terminal.id;
  }, repo);
  await expect.poll(() => git("ls-files", "--others", "--", "shell-proof.txt")).toBe("shell-proof.txt");
  await page.evaluate(id => window.crab.termKill(id), id);
  assert.match(readFileSync(path.join(repo, "shell-proof.txt"), "utf8"), /working/);
  await page.evaluate(() => window.crab.rpc("git_add_paths", { repo_id: "smoke", paths: ["shell-proof.txt"] }));
  assert.equal(git("diff", "--cached", "--name-only"), "shell-proof.txt");
  // The shell creates the redirected file before writing the proof.
  const proofText = file => existsSync(file) ? readFileSync(file, "utf8").trim() : "";
  if (platform !== "win") {
    const tasks = [["one", "Claude Code"], ["two", "OpenAI Codex"]];
    for (const [branch, cli] of tasks) {
      await action("repo:smoke");
      await expect.poll(async () => (await items()).some(([id]) => id === "worktree")).toBe(true);
      await action("worktree");
      await page.getByLabel("New branch", { exact: true }).fill(branch, { timeout: 5000 });
      await page.getByRole("button", { name: "Choose worktree CLI" }).click();
      await page.getByRole("menuitem", { name: cli, exact: true }).press("ArrowRight");
      await page.getByRole("menuitem", { name: new RegExp("^Launch " + cli) }).press("Enter");
      await page.getByRole("button", { name: "Create and launch " + cli }).click();
      const checkout = repo + "-" + branch;
      await expect.poll(async () => {
        const error = await page.getByRole("dialog").getByRole("alert").first().textContent({ timeout: 100 }).catch(() => "");
        return error || proofText(path.join(checkout, "started.txt"));
      }, { timeout: 15000 }).toBe(checkout);
      assert.equal(git("-C", checkout, "branch", "--show-current"), branch);
    }
    for (const [branch, cli] of tasks) {
      const tab = (await items()).find(([id, name]) => id.startsWith("tab:") && name === cli);
      assert.ok(tab, "running session for " + cli);
      await action(tab[0]);
      await expect(page.getByRole("banner")).toContainText("repo-" + branch);
      await terminalPage.locator("canvas:visible").first().click();
      await page.keyboard.type(branch);
      await page.keyboard.press("Enter");
      const proof = path.join(repo + "-" + branch, "finished.txt");
      await expect.poll(() => proofText(proof)).toBe(branch);
    }
    await action("repo:smoke");
    await expect(page.getByRole("banner")).toContainText("repo");
    await action("preset:builtin-codex");
    await expect.poll(() => proofText(path.join(repo, "started.txt"))).toBe(repo);
    assert.equal(git("branch", "--show-current"), "main");
    assert.equal(git("diff", "--cached", "--name-only"), "shell-proof.txt");
    const points = await page.evaluate(() => window.crab.rpc("workspace_recovery", { repo_id: "smoke" }));
    assert.ok(points.some(entry => entry.reason === "agent"));
  }
  await action("view:explorer");
  const recovery = page.getByRole("button", { name: "Recovery", exact: true });
  await recovery.click({ timeout: 5000 });
  await expect(page.getByRole("dialog")).toContainText("Before pull");
  await expect(page.getByRole("dialog")).toContainText("Before checkout");
  await page.keyboard.press("Escape");

  const source = path.join(root, "offline");
  git("init", "-q", "-b", "main", source);
  const local = (...args) => git("-C", source, ...args);
  mkdirSync(path.join(source, ".crab"));
  mkdirSync(path.join(source, "models"));
  const binary = path.join(resources, "agent", "crab" + extension).replaceAll("\\", "/").replaceAll("'", "'\\''");
  local("config", "filter.crab.process", "'" + binary + "' filter-process");
  local("config", "filter.crab.required", "true");
  writeFileSync(path.join(source, ".crab/config.toml"), "[cache]\nchunk_cache_dir = " + JSON.stringify(path.join(root, "cache/chunks")) + "\n");
  writeFileSync(path.join(source, ".gitignore"), ".crab/\n");
  writeFileSync(path.join(source, ".gitattributes"), "*.bin filter=crab -text\n");
  const weights = path.join(source, "models", "weights.bin");
  const data = Buffer.alloc(4 * 1024 ** 2, 0x42);
  writeFileSync(weights, data);
  const tracked = path.join(source, "notes.txt");
  writeFileSync(tracked, "original");
  local("add", ".");
  local(...identity, "commit", "-qm", "Track weights");
  const pointer = execFileSync(path.join(resources, "agent/git/bin/git" + extension), ["show", ":models/weights.bin"], { cwd: source, env, encoding: "utf8" });
  assert.match(pointer, /^version https:\/\/crab/);
  writeFileSync(weights, pointer);
  // Record the pointer's stat size, as a pointer-only checkout would.
  local("add", "models/weights.bin");
  assert.equal(local("status", "--porcelain"), "");
  await page.evaluate(async path => {
    const handle = await window.crab.rpc("open_local", { repo_id: "offline", path });
    window.dispatchEvent(new CustomEvent("crab:repo-opened", { detail: { handle, path } }));
  }, source);
  await expect(page.getByRole("banner")).toContainText("offline");
  const estimate = await page.evaluate(() => window.crab.rpc("workspace_preview", { repo_id: "offline", kind: "publish", target: "HEAD" }));
  assert.equal(estimate.hydration, data.length);
  assert.equal(estimate.target, "origin/main");
  await recovery.click();
  writeFileSync(tracked, "checkpointed");
  await page.getByRole("button", { name: "Save checkpoint" }).click();
  await expect(page.getByText("No tracked differences.")).toBeVisible();
  await page.keyboard.press("Escape");
  writeFileSync(tracked, "later");
  await recovery.click();
  await page.getByRole("button", { name: "Restore file" }).click({ timeout: 5000 });
  await confirm.click();
  await expect.poll(() => readFileSync(tracked, "utf8")).toBe("checkpointed");
  await expect(page.getByText("Restored notes.txt")).toBeVisible();
  await page.getByRole("combobox", { name: /Compare with/ }).selectOption({ index: 2 }, { timeout: 5000 });
  await expect(page.getByRole("button", { name: "Restore file" })).toHaveCount(0);
  await expect(page.getByText("M notes.txt", { exact: true })).toBeVisible();
  await page.keyboard.press("Escape");
  const offline = page.getByRole("button", { name: "Offline files", exact: true });
  await page.evaluate(() => {
    window.crabPauseHydration = true;
    window.dispatchEvent(new Event("crab:network"));
  });
  await offline.click();
  const folder = page.getByRole("checkbox", { name: "models/", exact: true });
  await folder.check({ timeout: 5000 });
  await expect(page.getByRole("status").filter({ hasText: "unrestricted" })).toBeVisible();
  await page.getByRole("button", { name: "Save offline settings" }).click();
  assert.equal(readFileSync(weights, "utf8"), pointer);
  await page.evaluate(() => {
    window.crabPauseHydration = false;
    window.dispatchEvent(new Event("crab:wake"));
  });
  await offline.click();
  await expect.poll(async () => readFileSync(weights).equals(data) || await page.getByRole("dialog").innerText(), { timeout: 15000 }).toBe(true);
  await expect(folder).toBeChecked();
  await folder.uncheck();
  await page.getByLabel(/Hydrated storage budget/).fill("1");
  await page.getByLabel(/Free space automatically/).check();
  await page.getByRole("button", { name: "Save offline settings" }).click();
  await expect.poll(() => readFileSync(weights).equals(Buffer.from(pointer)), { timeout: 15000 }).toBe(true);
  assert.equal(local("show", ":models/weights.bin"), pointer.trim());
  await recovery.click();
  await page.getByRole("button", { name: "Preview in new worktree" }).click({ timeout: 5000 });
  await expect.poll(async () => local("worktree", "list").includes("-preview-") || await page.getByRole("dialog").innerText(), { timeout: 10000 }).toBe(true);
  await expect(page.getByRole("banner")).toContainText("offline-preview-");
  assert.equal(readFileSync(tracked, "utf8"), "checkpointed");
  } catch (error) {
    const dialog = page.getByRole("alertdialog");
    console.log("DIAG dialogs=" + await dialog.count() + " " + (await dialog.allInnerTexts()).join(" | ").slice(0, 600));
    for (const entry of (await page.evaluate(() => window.rpcLog ?? [])).slice(-45)) console.log("DIAG rpc " + JSON.stringify(entry));
    console.log("DIAG dialog=" + (await page.getByRole("dialog").allInnerTexts()).join(" | ").replaceAll("\n", " ").slice(0, 1500));
    console.log("DIAG head=" + git("log", "--oneline", "-3").replaceAll("\n", " / "));
    console.log("DIAG status=" + git("status", "--short", "--branch").replaceAll("\n", " / "));
    for (const line of execFileSync("ps", ["-eo", "pid,ppid,etime,stat,args"], { encoding: "utf8" }).split("\n").filter(line => /git|crab|agent|filter/.test(line)).slice(0, 40)) console.log("DIAG ps " + line.slice(0, 220));
    console.log("DIAG body=" + (await page.locator("body").innerText()).replaceAll("\n", " ").slice(0, 1500));
    throw error;
  }
});

async function openTestRepo(page, repo) {
  await page.evaluate(async path => {
    const handle = await window.crab.rpc("open_local", { repo_id: "smoke", path });
    window.dispatchEvent(new CustomEvent("crab:repo-opened", { detail: { handle, path } }));
  }, repo);
  await expect(page.getByRole("banner")).toContainText("repo");
}

test("detached file and terminal windows share the live workspace", { timeout: 90_000 }, async t => {
  const { page, repo, detached } = await launch(t);
  await openTestRepo(page, repo);
  await page.locator('[role="treeitem"][data-item-path="example.txt"]').first().click();
  await page.getByRole("button", { name: "example.txt", exact: true }).first().click({ button: "right" });
  await page.getByText("Open in new window", { exact: true }).click();
  await expect.poll(() => page.evaluate(() => window.shellMessages.some(m => m.startsWith("detach:")))).toBe(true);
  const file = await detached();
  await expect(file.getByText("Hello Crab", { exact: false }).first()).toBeVisible({ timeout: 12000 });
  await page.locator('[role="treeitem"][data-item-path="audio.wav"]').first().click();
  await page.getByRole("button", { name: "audio.wav", exact: true }).first().click({ button: "right" });
  await page.getByText("Open in new window", { exact: true }).click();
  await expect.poll(() => page.evaluate(() => window.shellMessages.filter(m => m.startsWith("detach:")).length)).toBe(2);
  const audio = await detached();
  const source = await audio.locator("audio").getAttribute("src", { timeout: 12000 });
  assert.ok(source?.startsWith("/media/"));
  await audio.close();
  await expect.poll(() => page.evaluate(async url => (await fetch(url)).status, source)).toBe(410);
  await page.getByRole("banner").getByRole("button", { name: "Terminal", exact: true }).click();
  const screen = page.getByLabel("Terminal page", { exact: true }).locator("canvas").first();
  await expect(screen).toBeVisible({ timeout: 15000 });
  await page.locator("[data-tab-id]").first().hover();
  await page.locator("[data-tab-id]").first().getByRole("button", { name: /in new window/ }).click({ timeout: 5000 });
  await expect.poll(() => page.evaluate(() => window.shellMessages.filter(m => m.startsWith("detach:")).length)).toBe(3);
  const terminal = await detached();
  await terminal.locator("canvas").first().click({ timeout: 15000 });
  await terminal.keyboard.type("echo mirror > mirror.txt");
  await terminal.keyboard.press("Enter");
  await expect.poll(() => existsSync(path.join(repo, "mirror.txt"))).toBe(true);
  await terminal.close();
  await file.evaluate(() => localStorage.setItem("pane-ephemeral", "true"));
  await file.close();
  await screen.click();
  await page.keyboard.type("echo parent > parent.txt");
  await page.keyboard.press("Enter");
  await expect.poll(() => existsSync(path.join(repo, "parent.txt"))).toBe(true);
  await page.getByRole("banner").getByRole("button", { name: "Activity", exact: true }).click();
  await page.getByRole("button", { name: "Open activity in new window" }).click({ timeout: 5000 });
  await expect.poll(() => page.evaluate(() => window.shellMessages.filter(m => m.startsWith("detach:")).length)).toBe(4);
  const activity = await detached();
  await expect(activity.locator("#activity-drawer")).toBeVisible();
  await expect(activity.getByRole("alert")).toHaveCount(0);
  await activity.close();
  assert.equal(await page.evaluate(() => localStorage.getItem("pane-ephemeral")), null);
});

test("read-only mount exposes committed content outside the worktree", { timeout: 90_000 }, async t => {
  const { page, root, repo, git, resources, extension, env } = await launch(t);
  const binary = path.join(resources, "agent", "crab" + extension);
  const point = process.platform === "win32"
    ? Array.from("ZYXWVUTSRQPONMLKJIHGFED", letter => letter + ":\\").find(drive => !existsSync(drive))
    : path.join(root, "mount");
  if (process.platform !== "win32") mkdirSync(point);
  git("branch", "alternate");
  await openTestRepo(page, repo);
  writeFileSync(path.join(repo, "example.txt"), "uncommitted");
  await page.getByRole("button", { name: "On-demand mounts" }).click();
  await page.getByLabel("Mount folder").fill(repo);
  const mount = page.getByRole("button", { name: "Mount read-only" });
  await mount.click();
  await expect(page.getByRole("alert").filter({ hasText: "outside this repository" })).toBeVisible();
  const check = spawnSync(binary, ["mount", "doctor", "--json"], { env, encoding: "utf8" });
  if (!point || check.status !== 0 || !JSON.parse(check.stdout).summary.ready) {
    t.diagnostic("No usable system mount client. Checked rejection of a nested mount.");
    return;
  }
  await page.getByLabel("Mount folder").fill(point);
  try {
    await mount.click();
    const unmount = page.getByRole("button", { name: "Unmount", exact: true });
    await expect.poll(async () => await unmount.isVisible() || await page.getByRole("dialog").innerText(), { timeout: 30000 }).toBe(true);
    assert.equal(readFileSync(path.join(point, "example.txt"), "utf8"), "Hello Crab");
    await page.getByRole("dialog").getByRole("button", { name: "Refresh", exact: true }).click();
    await page.getByRole("button", { name: "Switch ref" }).click({ timeout: 15000 });
    const ref = page.getByRole("dialog", { name: "Switch mount to branch or ref" }).getByRole("textbox");
    await ref.fill("alternate", { timeout: 5000 });
    await ref.press("Enter");
    await expect(page.getByRole("dialog")).toContainText("alternate", { timeout: 15000 });
    await unmount.click();
    await page.getByRole("alertdialog").getByRole("button", { name: "Confirm" }).click();
    await expect(unmount).toBeHidden({ timeout: 15000 });
    assert.equal(existsSync(path.join(point, "example.txt")), false);
  } finally {
    if (existsSync(path.join(point, "example.txt"))) execFileSync(binary, ["unmount", "-m", point], { env });
  }
});

test("dataset comparison shows structured metadata in a detached worktree", { timeout: 90_000 }, async t => {
  const { page, repo, git, identity, detached } = await launch(t);
  const dataset = path.join(repo, "dataset.json");
  writeFileSync(dataset, JSON.stringify({ summary: { rows: 100 } }));
  function tensor(count) {
    const header = Buffer.from(JSON.stringify({ weights: { dtype: "U8", shape: [count], data_offsets: [0, count] } }));
    const length = Buffer.alloc(8);
    length.writeBigUInt64LE(BigInt(header.length));
    writeFileSync(path.join(repo, "model.safetensors"), Buffer.concat([length, header, Buffer.alloc(count)]));
  }
  const parquet = path.join(repo, "table.parquet");
  const fixture = name => readFileSync(new URL("../tests/fixtures/metadata-" + name + ".parquet", import.meta.url));
  writeFileSync(parquet, fixture("before"));
  tensor(8);
  git("add", "dataset.json", "model.safetensors", "table.parquet");
  git(...identity, "commit", "-qm", "Metadata");
  writeFileSync(dataset, JSON.stringify({ summary: { rows: 250 } }));
  writeFileSync(parquet, fixture("after"));
  tensor(16);
  await openTestRepo(page, repo);
  await page.getByRole("button", { name: "Open worktree changes in new window" }).click({ timeout: 8000 });
  await expect.poll(() => page.evaluate(() => window.shellMessages.some(m => m.startsWith("detach:")))).toBe(true);
  const changes = await detached();
  await changes.getByRole("button", { name: "Compare metadata" }).click({ timeout: 15000 });
  await expect(changes.getByRole("row").filter({ hasText: "Metadata/summary/rows" })).toHaveText("Metadata/summary/rows100250");
  await changes.getByRole("button", { name: /model.safetensors/ }).click({ timeout: 5000 });
  await changes.getByRole("button", { name: "Compare metadata" }).click({ timeout: 5000 });
  await expect(changes.getByRole("row").filter({ hasText: "Tensor · weights" })).toHaveText(/U8 \[8\]U8 \[16\]/i);
  await changes.getByRole("button", { name: /table.parquet/ }).click({ timeout: 5000 });
  await changes.getByRole("button", { name: "Compare metadata" }).click({ timeout: 5000 });
  await expect(changes.getByRole("row").filter({ hasText: "Column · second" })).toContainText("—2 · ");
  assert.deepEqual(readFileSync(parquet), fixture("after"));
  assert.equal(git("show", ":dataset.json"), JSON.stringify({ summary: { rows: 100 } }));
  await changes.close();
});
