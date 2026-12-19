import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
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

test("packaged WebKit renderer uses local Git, media and the terminal", { timeout: 90_000 }, async t => {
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
  writeFileSync(path.join(repo, "audio.wav"), "RIFF1234WAVE");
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
  const page = await browser.newPage();
  page.on("pageerror", error => console.error(error.message));
  await page.addInitScript(() => {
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
  await page.getByRole("alertdialog").getByRole("button", { name: "Cancel" }).click({ timeout: 5000 });
  assert.equal(git("-C", remote, "rev-parse", "main"), incoming);
  await action("git.push");
  await confirm.click({ timeout: 5000 });
  await expect.poll(() => git("-C", remote, "rev-parse", "main")).toBe(git("rev-parse", "HEAD"));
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
        return error || existsSync(path.join(checkout, "started.txt"));
      }, { timeout: 15000 }).toBe(true);
      assert.equal(readFileSync(path.join(checkout, "started.txt"), "utf8").trim(), checkout);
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
      await expect.poll(() => existsSync(proof)).toBe(true);
      assert.equal(readFileSync(proof, "utf8").trim(), branch);
    }
    await action("repo:smoke");
    await expect(page.getByRole("banner")).toContainText("repo");
    await action("preset:builtin-codex");
    await expect.poll(() => existsSync(path.join(repo, "started.txt"))).toBe(true);
    assert.equal(readFileSync(path.join(repo, "started.txt"), "utf8").trim(), repo);
    assert.equal(git("branch", "--show-current"), "main");
    assert.equal(git("diff", "--cached", "--name-only"), "shell-proof.txt");
  }
});
