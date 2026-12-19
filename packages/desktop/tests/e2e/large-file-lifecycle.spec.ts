import { desktopApp } from "./native-app";
import { test, expect } from "@playwright/test";
import { execFileSync, spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { existsSync, chmodSync, mkdtempSync, mkdirSync, writeFileSync, readFileSync, renameSync, rmSync, utimesSync } from "node:fs";
import * as path from "node:path";
import { tmpdir } from "node:os";
import { answerConfirmation, call, packagedExecutable } from "./packaged-app";
import type { ChunkDiffMetrics } from "../../src/ipc";
import type { FileTransferActivity, FileTransferSource } from "../../services/file-transfers";

test("path staging preserves literal selection and safely unstages an unborn repository", async () => {
  const root = mkdtempSync(path.join(process.env.CARGO_TARGET_DIR ?? tmpdir(), "desktop-staging-paths-"));
  const source = path.join(root, "source");
  mkdirSync(source);
  const git = (args: string[]) => execFileSync("git", ["--literal-pathspecs", ...args], { cwd: source, stdio: "pipe" }).toString();
  git(["init", "--initial-branch=main"]);
  for (const file of ["data[1].txt", "data1.txt"]) writeFileSync(path.join(source, file), file);
  const application = await desktopApp.launch({ executablePath: packagedExecutable(), args: [`--user-data-dir=${path.join(root, "profile")}`] });
  try {
    const page = await application.firstWindow();
    await page.getByRole("button", { name: "Skip", exact: true }).click();
    await page.getByRole("button", { name: "No thanks", exact: true }).click();
    await call(page, "open_local", { repo_id: "staging-paths", path: source });
    await call(page, "git_add_paths", { repo_id: "staging-paths", paths: ["data[1].txt"] });
    expect(git(["ls-files"]).trim()).toBe("data[1].txt");
    await call(page, "git_add_paths", { repo_id: "staging-paths", paths: ["."] });
    const before = git(["ls-files", "--stage"]);
    const error = await page.evaluate(async () => {
      try { await window.crab.rpc("git_reset_paths", { repo_id: "staging-paths", paths: [] }); return null; }
      catch (error) { return error instanceof Error ? error.message : JSON.stringify(error); }
    });
    expect(error).toContain("Select at least one file to unstage");
    expect(git(["ls-files", "--stage"])).toBe(before);
    await call(page, "git_reset_paths", { repo_id: "staging-paths", paths: ["data[1].txt"] });
    expect(git(["ls-files"]).trim()).toBe("data1.txt");
    await call(page, "git_reset_paths", { repo_id: "staging-paths", paths: ["."] });
    expect(git(["ls-files"])).toBe("");
    for (const file of ["data[1].txt", "data1.txt"]) expect(readFileSync(path.join(source, file), "utf8")).toBe(file);
  } finally {
    await application.close();
    rmSync(root, { recursive: true, force: true });
  }
});

test("whole-file restoration protects literal selections, staging and pending editor buffers", async () => {
  test.setTimeout(120_000);
  const root = mkdtempSync(path.join(process.env.CARGO_TARGET_DIR ?? tmpdir(), "desktop-restore-"));
  const source = path.join(root, "source"); mkdirSync(source);
  const env = { ...process.env, GIT_CONFIG_NOSYSTEM: "1", GIT_CONFIG_GLOBAL: path.join(root, "gitconfig") };
  writeFileSync(env.GIT_CONFIG_GLOBAL, "");
  const git = (args: string[]) => execFileSync("git", ["--literal-pathspecs", ...args], { cwd: source, env, stdio: "pipe" });
  git(["init", "--initial-branch=main"]);
  const files = ["data[1].bin", "data1.bin", "other.bin"];
  const head = Buffer.alloc(4096, 1), staged = Buffer.alloc(4096, 2), dirty = Buffer.alloc(4096, 3);
  head[0] = 0; staged[0] = 0; dirty[0] = 0;
  for (const file of files) writeFileSync(path.join(source, file), head);
  writeFileSync(path.join(source, "note.md"), "INDEX_NOTE\n");
  git(["add", "."]); git(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false", "commit", "-m", "Restoration fixture"]);
  for (const file of files) writeFileSync(path.join(source, file), staged);
  git(["add", "--", ...files]);
  const index = git(["ls-files", "--stage", "-z"]);
  const editTrackedFiles = () => {
    // The staged and dirty fixtures have the same size. Give the edits a
    // distinct mtime so Git detects them even on coarse filesystem clocks.
    const modified = new Date(Date.now() - 2_000);
    for (const file of files) {
      const target = path.join(source, file);
      writeFileSync(target, dirty);
      utimesSync(target, modified, modified);
    }
  };
  editTrackedFiles();
  writeFileSync(path.join(source, "untracked.bin"), dirty);
  const application = await desktopApp.launch({ executablePath: packagedExecutable(), args: [`--user-data-dir=${path.join(root, "profile")}`], env: Object.fromEntries(Object.entries(env).filter((entry): entry is [string, string] => typeof entry[1] === "string")) });
  try {
    const page = await application.firstWindow();
    await page.getByRole("button", { name: "Skip", exact: true }).click();
    await page.getByRole("button", { name: "No thanks", exact: true }).click();
    const handle = await call(page, "open_local", { repo_id: "restore", path: source });
    await page.evaluate(({ handle, source }) => window.dispatchEvent(new CustomEvent("crab:repo-opened", { detail: { handle, path: source } })), { handle, source });
    const primary = page.getByRole("navigation", { name: "Primary", exact: true });
    const changes = async () => { await primary.getByRole("button", { name: "Git", exact: true }).click(); await page.getByRole("button", { name: "Changes", exact: true }).click(); };
    // Inactive panels and the editor retain the filename. Use a visible row
    // that owns the requested action before revealing its hover controls.
    const row = (file: string) => page.locator("div[title]").filter({
      has: page.getByRole("button", { name: `Discard changes in ${file}`, exact: true, includeHidden: true }),
    }).and(page.locator(":visible")).first();
    const discard = async (file: string) => { await row(file).hover(); await row(file).getByRole("button", { name: `Discard changes in ${file}`, exact: true }).click(); };
    await changes();

    await discard(files[0]);
    await answerConfirmation(page, /^Restore /, false);
    expect(readFileSync(path.join(source, files[0]))).toEqual(dirty);

    await discard(files[0]);
    await answerConfirmation(page, /^Restore /);
    await expect.poll(() => readFileSync(path.join(source, files[0])).equals(staged)).toBe(true);
    expect(readFileSync(path.join(source, files[1]))).toEqual(dirty);
    await row(files[1]).click();
    await page.getByRole("button", { name: "Discard entire file change", exact: true }).click();
    await answerConfirmation(page, /^Restore /);
    await expect.poll(() => readFileSync(path.join(source, files[1])).equals(staged)).toBe(true);
    expect(git(["ls-files", "--stage", "-z"])).toEqual(index);
    await expect(page.getByText("Index vs HEAD", { exact: true })).toBeVisible();
    await expect(page.getByRole("button", { name: "Discard entire file change", exact: true })).toBeDisabled();
    editTrackedFiles();
    await page.getByRole("radiogroup", { name: "View mode", exact: true }).locator("..").getByRole("button", { name: "Refresh", exact: true }).click();
    for (const file of files.slice(0, 2)) await row(file).click({ modifiers: [process.platform === "darwin" ? "Meta" : "Control"] });
    await page.getByRole("button", { name: "Discard selected files", exact: true }).click();
    await answerConfirmation(page, /^Restore /);
    for (const file of files.slice(0, 2)) await expect.poll(() => readFileSync(path.join(source, file)).equals(staged)).toBe(true);
    expect(readFileSync(path.join(source, files[2]))).toEqual(dirty);
    expect(readFileSync(path.join(source, "untracked.bin"))).toEqual(dirty);
    expect(git(["ls-files", "--stage", "-z"])).toEqual(index);
    await page.screenshot({ path: test.info().outputPath("whole-file-restore-selected.png") });
    await page.getByRole("button", { name: "Activity", exact: true }).click();
    await expect(page.getByText("Verified and restored", { exact: true })).toHaveCount(3);
    await expect(page.getByText("2 of 2 files restored", { exact: true })).toBeInViewport();
    const activity = await call(page, "activity_file_transfers", {}) as unknown as FileTransferActivity;
    const batch = activity.jobs.find(job => job.op === "restore" && job.intent.paths.length === 2)!;
    const versions = await call(page, "activity_file_sources", { job_id: batch.job_id, start: 0, limit: 50 }) as unknown as FileTransferSource[];
    expect(versions).toEqual(batch.intent.paths.map((file, position) => ({ position, path: file, kind: "git", hash: git(["rev-parse", `:${file}`]).toString().trim(), size: staged.length, mode: "100644" })));
    await page.getByRole("button", { name: "restore · source", exact: true }).first().click();
    await page.getByText("Captured source versions", { exact: true }).scrollIntoViewIfNeeded();
    await expect(page.getByText(versions[0].hash, { exact: true }).first()).toBeVisible();
    await page.screenshot({ path: test.info().outputPath("whole-file-restore-activity.png") });
    const sourceReceipt = async (hash: string) => application.evaluate(({ app }, { jobId, hash }) => {
      const modules = process.getBuiltinModule("node:module") as typeof import("node:module");
      const require = modules.createRequire(`${app.getAppPath()}/package.json`);
      const Database = require("better-sqlite3") as typeof import("better-sqlite3");
      const db = new Database(`${app.getPath("userData")}/ssh-enhanced.db`);
      try { db.prepare("UPDATE file_transfer_sources SET hash=? WHERE job_id=? AND position=0").run(hash, jobId); }
      finally { db.close(); }
    }, { jobId: batch.job_id, hash });
    await sourceReceipt("invalid");
    const card = page.getByRole("button", { name: "restore · source", exact: true }).first();
    await card.click(); await card.click();
    const sourceFailure = page.getByRole("alert").filter({ has: page.getByRole("button", { name: "Reload sources", exact: true }) });
    await expect(sourceFailure).toContainText("invalid captured source");
    await sourceReceipt(versions[0].hash);
    await page.getByRole("button", { name: "Reload sources", exact: true }).click();
    await expect(sourceFailure).toHaveCount(0);
    await page.getByRole("button", { name: "Close activity drawer", exact: true }).click();
    const receiptFault = async (enabled: boolean) => application.evaluate(({ app }, enabled) => {
      const modules = process.getBuiltinModule("node:module") as typeof import("node:module");
      const require = modules.createRequire(`${app.getAppPath()}/package.json`);
      const Database = require("better-sqlite3") as typeof import("better-sqlite3");
      const db = new Database(`${app.getPath("userData")}/ssh-enhanced.db`);
      try {
        db.exec(enabled ? "CREATE TRIGGER deny_transfer_admission BEFORE INSERT ON file_transfer_jobs BEGIN SELECT RAISE(ABORT,'Fixture receipt storage unavailable'); END" : "DROP TRIGGER deny_transfer_admission");
      } finally { db.close(); }
    }, enabled);
    await receiptFault(true);
    await discard(files[2]);
    await answerConfirmation(page, /^Restore /);
    expect(readFileSync(path.join(source, files[2]))).toEqual(dirty);
    await page.getByRole("button", { name: "Activity", exact: true }).click();
    const activityFailure = page.getByRole("alert").filter({ has: page.getByRole("button", { name: "Reload Activity", exact: true }) });
    await expect(activityFailure).toContainText("Activity could not save");
    await expect(activityFailure).toBeInViewport();
    await page.screenshot({ path: test.info().outputPath("ui-activity-storage-failure.png") });
    await receiptFault(false);
    await page.getByRole("button", { name: "Reload Activity", exact: true }).click();
    await expect(activityFailure).toHaveCount(0);
    await page.getByRole("button", { name: "Close activity drawer", exact: true }).click();
    await discard(files[2]);
    await answerConfirmation(page, /^Restore /);
    await expect.poll(() => readFileSync(path.join(source, files[2])).equals(staged)).toBe(true);
    expect(git(["ls-files", "--stage", "-z"])).toEqual(index);

    await primary.getByRole("button", { name: "Files", exact: true }).click();
    await page.locator('[role="treeitem"][data-item-path="note.md"]').click();
    const editor = page.locator(".monaco-editor .view-lines");
    await expect(editor).toContainText("INDEX_NOTE");
    chmodSync(source, 0o500);
    await editor.click(); await page.keyboard.press(process.platform === "darwin" ? "Meta+A" : "Control+A");
    await page.keyboard.insertText("PENDING_EDITOR_DRAFT"); await page.keyboard.press(process.platform === "darwin" ? "Meta+S" : "Control+S");
    await expect(page.getByRole("button", { name: "Retry saving", exact: true })).toBeVisible();
    chmodSync(source, 0o700);
    writeFileSync(path.join(source, "note.md"), "EXTERNAL_DISK_EDIT\n");
    await changes();
    await discard("note.md");
    await expect(page.getByText("Save or reload pending editor changes before restoring these files.", { exact: true })).toBeVisible();
    expect(readFileSync(path.join(source, "note.md"), "utf8")).toBe("EXTERNAL_DISK_EDIT\n");
    await primary.getByRole("button", { name: "Files", exact: true }).click();
    await expect(editor).toContainText("PENDING_EDITOR_DRAFT");
    await page.getByRole("button", { name: "Retry saving", exact: true }).click();
    await expect.poll(() => readFileSync(path.join(source, "note.md"), "utf8")).toBe("PENDING_EDITOR_DRAFT");
    await changes(); await discard("note.md");
    await answerConfirmation(page, /^Restore /);
    await expect.poll(() => readFileSync(path.join(source, "note.md"), "utf8")).toBe("INDEX_NOTE\n");
    await primary.getByRole("button", { name: "Files", exact: true }).click();
    await expect(editor).toContainText("INDEX_NOTE");
    expect(git(["ls-files", "--stage", "-z"])).toEqual(index);
    await page.screenshot({ path: test.info().outputPath("whole-file-restore-editor.png") });
  } finally { chmodSync(source, 0o700); await application.close(); rmSync(root, { recursive: true, force: true }); }
});

test("Crab and LFS UI lifecycle preserves bytes and staging across edits, rename and removal", async () => {
  test.skip(!process.env.CRAB_SDK_TEST_S3_BUCKET, "Requires the owned writable S3-compatible fixture");
  test.setTimeout(180_000);
  const executablePath = packagedExecutable();
  const resources = process.platform === "darwin" ? path.resolve(path.dirname(executablePath), "../Resources") : path.join(path.dirname(executablePath), "resources");
  const crab = path.join(resources, "agent", process.platform === "win32" ? "crab.exe" : "crab");
  const root = mkdtempSync(path.join(process.env.CARGO_TARGET_DIR ?? tmpdir(), "desktop-lifecycle-"));
  const source = path.join(root, "source");
  const clone = path.join(root, "clone");
  const files = ["model[1].bin", "model-lfs.bin"];
  const content = randomBytes(8 * 1024 ** 2);
  const edited = Buffer.from(content);
  randomBytes(4096).copy(edited, 4 * 1024 ** 2);
  const digest = (bytes: Uint8Array) => createHash("sha256").update(bytes).digest("hex");
  const profile = path.join(root, "profile");
  const env = { ...Object.fromEntries(Object.entries(process.env).filter((entry): entry is [string, string] => typeof entry[1] === "string")), PATH: `${path.dirname(crab)}${path.delimiter}${process.env.PATH ?? ""}`, CRAB_CACHE_DIR: path.join(root, "source-cache") };
  const appEnv = { ...env, AWS_ACCESS_KEY_ID: "invalid-ambient-access", AWS_SECRET_ACCESS_KEY: "invalid-ambient-secret", AWS_SESSION_TOKEN: "invalid-ambient-session", AWS_ENDPOINT_URL: "http://127.0.0.1:1", AWS_ENDPOINT_URL_S3: "http://127.0.0.1:1" };
  const git = (cwd: string, args: string[]) => execFileSync("git", ["--literal-pathspecs", ...args], { cwd, env, stdio: "pipe" });
  const xorbs = () => {
    // StoreLayout's canonical xorb prefix excludes LFS objects and Git metadata.
    const listing = JSON.parse(execFileSync("aws", ["--endpoint-url", process.env.AWS_ENDPOINT_URL!, "s3api", "list-objects-v2", "--bucket", process.env.CRAB_SDK_TEST_S3_BUCKET!, "--prefix", ".crab/xorbs/"], { env, stdio: "pipe" }).toString()) as { Contents?: Array<{ Key: string; Size: number }> };
    return new Map((listing.Contents ?? []).map(object => [object.Key, object.Size]));
  };
  mkdirSync(source);
  git(source, ["init", "--initial-branch=main"]);
  git(source, ["config", "user.name", "Desktop fixture"]);
  git(source, ["config", "user.email", "desktop@example.invalid"]);
  git(source, ["config", "commit.gpgsign", "false"]);
  const url = `crab://${process.env.CRAB_SDK_TEST_S3_BUCKET}/desktop/${randomUUID()}`;
  execFileSync(crab, ["init", url], { cwd: source, env, stdio: "pipe" });
  writeFileSync(path.join(source, ".gitattributes"), "model-lfs.bin filter=lfs -text\n");
  writeFileSync(path.join(source, "other.txt"), "original\n");
  writeFileSync(path.join(source, ".gitignore"), ".crab/\n");
  git(source, ["add", "--", ".gitattributes", "crab.toml", ".gitignore", "other.txt"]);
  git(source, ["commit", "-m", "Repository fixture"]);
  writeFileSync(path.join(source, "other.txt"), "retain this staged change\n");
  git(source, ["add", "--", "other.txt"]);
  const unrelated = git(source, ["ls-files", "--stage", "-z", "--", "other.txt"]);
  for (const file of files) writeFileSync(path.join(source, file), content);
  let application: Awaited<ReturnType<typeof desktopApp.launch>> | undefined;
  let failed = false;
  try {
    application = await desktopApp.launch({ executablePath, args: [`--user-data-dir=${profile}`], env: appEnv });
    let page = await application.firstWindow();
    await page.getByRole("button", { name: "Skip", exact: true }).click();
    await page.getByRole("button", { name: "No thanks", exact: true }).click();
    const openSource = async () => {
      const handle = await call(page, "open_local", { repo_id: "lifecycle-source", path: source });
      await page.evaluate(({ handle, source }) => window.dispatchEvent(new CustomEvent("crab:repo-opened", { detail: { handle, path: source } })), { handle, source });
    };
    const openClone = async () => {
      const handle = await call(page, "open_local", { repo_id: "lifecycle-clone", path: clone });
      await page.evaluate(({ handle, clone }) => window.dispatchEvent(new CustomEvent("crab:repo-opened", { detail: { handle, path: clone } })), { handle, clone });
    };
    await openSource();
    const primary = () => page.getByRole("navigation", { name: "Primary", exact: true });
    await page.getByRole("button", { name: "Settings", exact: true }).click();
    await page.getByRole("button", { name: "Storage & Cache", exact: true }).click();
    const connections = page.getByRole("region", { name: "Storage connections", exact: true });
    await connections.getByRole("button", { name: "Add connection", exact: true }).click();
    await connections.getByLabel("Connection name", { exact: true }).fill("Lifecycle storage");
    await connections.getByLabel("Bucket", { exact: true }).fill(process.env.CRAB_SDK_TEST_S3_BUCKET!);
    await connections.getByLabel("Signing region", { exact: true }).fill(process.env.AWS_REGION!);
    await connections.getByLabel("Endpoint URL (optional)", { exact: true }).fill(process.env.AWS_ENDPOINT_URL!);
    await connections.getByLabel("Access key ID", { exact: true }).fill(process.env.AWS_ACCESS_KEY_ID!);
    await connections.getByLabel("Secret access key", { exact: true }).fill(process.env.AWS_SECRET_ACCESS_KEY!);
    await connections.getByRole("button", { name: "Save connection", exact: true }).click();
    await connections.getByRole("button", { name: "Use connection", exact: true }).click();
    await expect(connections.getByRole("status")).toContainText("Connection selected for this repository");
    await primary().getByRole("button", { name: "Large Files", exact: true }).click();
    await page.getByRole("button", { name: "Track & Stage", exact: true }).click();
    for (const file of files) await page.getByText(file, { exact: true }).locator("../..").getByRole("checkbox").check();
    await page.getByRole("button", { name: "Track 2 files", exact: true }).click();
    await page.getByRole("button", { name: "Track 2 files", exact: true }).click();
    await expect(page.getByText("Ready to commit", { exact: true })).toBeVisible();
    await page.getByLabel("Commit message for tracked files", { exact: true }).fill("Publish both large-file formats");
    await page.getByRole("button", { name: "Commit", exact: true }).click();
    await expect(page.getByText(/^Committed/)).toBeVisible();
    const first = git(source, ["rev-parse", "HEAD"]).toString().trim();
    expect(git(source, ["show", "HEAD:model-lfs.bin"]).toString()).toContain(`oid sha256:${digest(content)}`);
    const pointers = files.map(file => git(source, ["show", `HEAD:${file}`]));
    expect(git(source, ["ls-files", "--stage", "-z", "--", "other.txt"])).toEqual(unrelated);
    await page.getByRole("button", { name: /^Push(?: \d+ commits?)? to origin$/ }).click();
    await expect(page.getByText("Push complete", { exact: true })).toBeVisible({ timeout: 40_000 });
    const firstXorbs = xorbs();
    expect(firstXorbs.size).toBeGreaterThan(0);
    await page.screenshot({ path: test.info().outputPath("ui-lifecycle-published.png") });

    await page.getByRole("button", { name: "Clone Repository", exact: true }).click();
    const dialog = page.getByRole("dialog", { name: "Clone Repository", exact: true });
    await dialog.getByRole("button", { name: "Crab Storage", exact: true }).click();
    await dialog.getByPlaceholder("crab://bucket/repo", { exact: true }).fill(url);
    await dialog.locator('input[placeholder^="/path/to/parent/"]').fill(clone);
    await dialog.getByRole("button", { name: "Use connection", exact: true }).click();
    await dialog.getByRole("button", { name: "Clone", exact: true }).click();
    await expect(dialog).toHaveCount(0, { timeout: 40_000 });
    expect(git(clone, ["rev-parse", "HEAD"]).toString().trim()).toBe(first);
    for (let index = 0; index < files.length; index++) expect(readFileSync(path.join(clone, files[index]))).toEqual(pointers[index]);
    await page.screenshot({ path: test.info().outputPath("ui-lifecycle-lazy-clone.png") });

    // A fresh application/cache proves reconstruction cannot use source staging.
    await application.close();
    application = await desktopApp.launch({ executablePath, args: [`--user-data-dir=${profile}`], env: { ...appEnv, CRAB_CACHE_DIR: path.join(root, "cold-clone-cache") } });
    page = await application.firstWindow();
    await expect(page.getByRole("button", { name: "Repository overview", exact: true })).toContainText("clone", { timeout: 30_000 });
    const palette = async (label: string) => {
      await page.keyboard.press(process.platform === "darwin" ? "Meta+Shift+P" : "Control+Shift+P");
      const dialog = page.getByRole("dialog", { name: "Command palette", exact: true });
      await dialog.getByRole("combobox").fill(label);
      await dialog.getByRole("option").filter({ hasText: label }).click();
      await expect(dialog).toHaveCount(0);
    };
    const holdPreparation = async () => application!.evaluate(({ app }) => {
      const modules = process.getBuiltinModule("node:module") as typeof import("node:module");
      const require = modules.createRequire(`${app.getAppPath()}/package.json`);
      const { Agent } = require(`${app.getAppPath()}/dist-services/agent.cjs`) as typeof import("../../services/agent");
      const original = Agent.prototype.request;
      let release!: () => void;
      const gate = new Promise<void>(resolve => { release = resolve; });
      const state = globalThis as typeof globalThis & { transferPreparation: { arrivals: number; settled: number; release: () => void } };
      state.transferPreparation = { arrivals: 0, settled: 0, release: () => { Agent.prototype.request = original; release(); } };
      Agent.prototype.request = async function (method, params) {
        if (method !== "files_materialize") return original.call(this, method, params);
        state.transferPreparation.arrivals++;
        await gate;
        try { return await original.call(this, method, params); }
        finally { state.transferPreparation.settled++; }
      };
    });
    const history = async () => await call(page, "activity_file_transfers", {}) as unknown as FileTransferActivity;
    const preparationEntered = async () => expect.poll(() => application!.evaluate(() =>
      (globalThis as typeof globalThis & { transferPreparation: { arrivals: number } }).transferPreparation.arrivals)).toBe(1);
    const activity = async () => {
      await page.getByRole("button", { name: "Activity", exact: true }).click();
      await expect(page.getByRole("button", { name: "Close activity drawer", exact: true })).toBeInViewport();
    };
    await holdPreparation();
    await palette("Crab: Hydrate All");
    await preparationEntered();
    const admitted = (await history()).jobs.find(job => job.status === "running")!;
    expect(admitted.intent.paths.slice().sort()).toEqual(files.slice().sort());
    expect(admitted.intent.storageConnectionId).not.toBeNull();
    await page.reload();
    await expect(page.getByRole("button", { name: "Repository overview", exact: true })).toContainText("clone");
    await activity();
    await expect(page.getByText("Waiting for native admission…", { exact: true })).toBeInViewport();
    await new Promise<void>((resolve, reject) => {
      const second = spawn(executablePath, [`--user-data-dir=${profile}`], { env: appEnv, stdio: "ignore" });
      const deadline = setTimeout(() => { second.kill("SIGKILL"); reject(new Error("Second profile owner did not exit")); }, 10_000);
      second.once("error", error => { clearTimeout(deadline); reject(error); });
      second.once("exit", code => { clearTimeout(deadline); if (code === 0) resolve(); else reject(new Error(`Second profile owner exited ${code}`)); });
    });
    expect((await history()).jobs.find(job => job.job_id === admitted.job_id)?.status).toBe("running");
    await page.getByRole("button", { name: "Cancel materialization", exact: true }).click();
    await expect.poll(async () => (await history()).jobs.find(job => job.job_id === admitted.job_id)?.status).toBe("cancelled");
    await application.evaluate(() => (globalThis as typeof globalThis & { transferPreparation: { release: () => void } }).transferPreparation.release());
    await expect.poll(() => application!.evaluate(() => (globalThis as typeof globalThis & { transferPreparation: { settled: number } }).transferPreparation.settled)).toBe(1);
    for (let index = 0; index < files.length; index++) expect(readFileSync(path.join(clone, files[index]))).toEqual(pointers[index]);
    await page.screenshot({ path: test.info().outputPath("ui-activity-preparation-cancelled.png") });

    await holdPreparation();
    await page.getByRole("button", { name: "Retry transfer", exact: true }).click();
    await answerConfirmation(page, /Hydrate 2 files/);
    await preparationEntered();
    const interrupted = (await history()).jobs.find(job => job.status === "running")!;
    expect(interrupted.job_id).not.toBe(admitted.job_id);
    // Kill only this owned main process after its real SQLite intent commits.
    // No native writer was sent; startup must retain unknown, never auto-replay.
    const exited = application.waitForEvent("close");
    application.process().kill("SIGKILL");
    await exited;
    application = await desktopApp.launch({ executablePath, args: [`--user-data-dir=${profile}`], env: { ...appEnv, CRAB_CACHE_DIR: path.join(root, "cold-clone-cache") } });
    page = await application.firstWindow();
    await expect(page.getByRole("button", { name: "Repository overview", exact: true })).toContainText("clone", { timeout: 30_000 });
    const recovered = (await history()).jobs.find(job => job.job_id === interrupted.job_id)!;
    expect(recovered).toMatchObject({ status: "interrupted", intent: interrupted.intent });
    expect(recovered.nativeSessionId).toBeUndefined();
    for (let index = 0; index < files.length; index++) expect(readFileSync(path.join(clone, files[index]))).toEqual(pointers[index]);
    await activity();
    await expect(page.getByText("Outcome unknown. Check the working files.", { exact: true })).toBeInViewport();
    await page.screenshot({ path: test.info().outputPath("ui-activity-restart-unknown.png") });

    await page.getByRole("button", { name: "Retry transfer", exact: true }).first().click();
    await answerConfirmation(page, /Hydrate 2 files/);
    for (const file of files) await expect.poll(() => digest(readFileSync(path.join(clone, file))), { timeout: 40_000 }).toBe(digest(content));
    await expect.poll(async () => (await history()).jobs.filter(job => job.op === "hydrate" && job.status === "done").length).toBe(1);
    const completedTransfer = (await history()).jobs.find(job => job.op === "hydrate" && job.status === "done")!;
    expect(completedTransfer.transfer).toMatchObject({ written_bytes: content.length * 2, files_published: 2 });
    expect(completedTransfer.intent).toEqual(interrupted.intent);
    expect(completedTransfer.nativeSessionId).not.toBe(interrupted.nativeSessionId);
    await page.screenshot({ path: test.info().outputPath("ui-activity-explicit-retry-complete.png") });
    await page.getByRole("button", { name: "Close activity drawer", exact: true }).click();
    expect(git(clone, ["status", "--porcelain", "--", ...files]).toString()).toBe("");
    await page.screenshot({ path: test.info().outputPath("ui-lifecycle-cold-hydration.png") });

    // Exercise the auxiliary entry points against real stored Crab/LFS content.
    await palette("Crab: Dehydrate All");
    await answerConfirmation(page, /^Dehydrate /, false);
    for (const file of files) expect(readFileSync(path.join(clone, file))).toEqual(content);

    await palette("Crab: Dehydrate All");
    await answerConfirmation(page, /^Dehydrate /);
    await expect(page.getByText("Dehydrated 2 files", { exact: true })).toBeVisible();
    for (let index = 0; index < files.length; index++) expect(readFileSync(path.join(clone, files[index]))).toEqual(pointers[index]);
    await page.getByRole("button", { name: "Settings", exact: true }).click();
    await page.getByRole("button", { name: "Storage & Cache", exact: true }).click();
    await page.getByPlaceholder("Name (e.g. training-subset)", { exact: true }).fill("Both large-file formats");
    await page.getByPlaceholder("data/train/**/*.parquet\nmodels/llama-7b/*.safetensors", { exact: true }).fill("model*.bin");
    await page.getByRole("button", { name: "Save profile", exact: true }).click();
    await page.getByRole("button", { name: "Run", exact: true }).click();
    await expect(page.getByRole("status").filter({ hasText: "Hydrated 2 files." })).toBeVisible();
    for (const file of files) expect(readFileSync(path.join(clone, file))).toEqual(content);
    await page.screenshot({ path: test.info().outputPath("ui-lifecycle-settings-prefetch.png") });

    const auxiliary = path.join(root, "qualification-worktree");
    git(clone, ["worktree", "add", "--detach", auxiliary, "HEAD"]);
    for (let index = 0; index < files.length; index++) writeFileSync(path.join(auxiliary, files[index]), pointers[index]);
    const auxiliaryIndex = git(auxiliary, ["ls-files", "--stage", "-z"]);
    await primary().getByRole("button", { name: "Git", exact: true }).click();
    await page.getByRole("button", { name: "Worktrees", exact: true }).click();
    await page.getByRole("button", { name: "View worktree qualification-worktree", exact: true }).click();
    for (const file of files) {
      await page.locator(`[role="treeitem"][data-item-path="${file}"]`).click({ button: "right" });
      await page.getByRole("button", { name: "Hydrate File", exact: true }).click();
      await expect.poll(() => readFileSync(path.join(auxiliary, file)).equals(content), { timeout: 30_000 }).toBe(true);
      expect(readFileSync(path.join(clone, file))).toEqual(content);
    }
    expect(git(auxiliary, ["ls-files", "--stage", "-z"])).toEqual(auxiliaryIndex);
    expect(git(auxiliary, ["status", "--porcelain"]).toString()).toBe("");
    await expect(page.getByText("2 hydrated", { exact: true })).toBeVisible();
    await page.screenshot({ path: test.info().outputPath("ui-lifecycle-auxiliary-worktree.png") });
    await page.getByRole("button", { name: "Close", exact: true }).click();

    for (const file of files) writeFileSync(path.join(source, file), edited);
    await openSource();
    await primary().getByRole("button", { name: "Git", exact: true }).click();
    await page.getByRole("button", { name: "Changes", exact: true }).click();
    for (const file of files) {
      const row = page.getByText(file, { exact: true }).and(page.locator(":visible")).first();
      await row.hover();
      const previous = git(source, ["rev-parse", `:${file}`]).toString();
      await page.getByRole("button", { name: `Stage ${file}`, exact: true }).click();
      await expect.poll(() => git(source, ["rev-parse", `:${file}`]).toString(), { timeout: 30_000 }).not.toBe(previous);
    }
    const stagedIndexBeforeRestore = git(source, ["ls-files", "--stage", "-z"]);
    for (const file of files) writeFileSync(path.join(source, file), content);
    await page.getByRole("radiogroup", { name: "View mode", exact: true }).locator("..").getByRole("button", { name: "Refresh", exact: true }).click();
    await page.getByText(files[0], { exact: true }).and(page.locator(":visible")).first().click({ button: "right" });
    await page.getByRole("menuitem", { name: "Discard Changes", exact: true }).click();
    await answerConfirmation(page, /^Restore /);
    await expect.poll(() => readFileSync(path.join(source, files[0])).equals(edited), { timeout: 30_000 }).toBe(true);
    await page.getByText(files[1], { exact: true }).and(page.locator(":visible")).first().click();
    await page.getByRole("button", { name: /Discard entire (?:pointer|file) change/ }).click();
    await answerConfirmation(page, /^Restore /);
    await expect.poll(() => readFileSync(path.join(source, files[1])).equals(edited), { timeout: 30_000 }).toBe(true);
    expect(git(source, ["ls-files", "--stage", "-z"])).toEqual(stagedIndexBeforeRestore);
    await page.screenshot({ path: test.info().outputPath("ui-lifecycle-managed-restore.png") });
    const diff = await call(page, "file_diff", { repo_id: "lifecycle-source", path: files[0], before: { kind: "revision", rev: first }, after: { kind: "index" } });
    expect(diff.status).toBe("modified");
    expect(diff.chunk_metrics).not.toBeNull();
    const metrics = diff.chunk_metrics as ChunkDiffMetrics;
    expect(metrics.unchanged_bytes).toBeGreaterThan(content.length * .8);
    expect(metrics.added_bytes).toBeGreaterThan(0);
    expect(metrics.added_bytes).toBeLessThan(content.length * .2);
    await test.info().attach("small-edit-chunk-reuse", { body: JSON.stringify(metrics), contentType: "application/json" });
    await primary().getByRole("button", { name: "Large Files", exact: true }).click();
    await page.getByRole("button", { name: "Track & Stage", exact: true }).click();
    await page.getByPlaceholder("Commit message", { exact: true }).and(page.locator(":visible")).fill("Publish the small edit");
    await page.getByRole("button", { name: "Refresh file list", exact: true }).click();
    await expect(page.getByPlaceholder("Commit message", { exact: true }).and(page.locator(":visible"))).toHaveValue("Publish the small edit");
    await page.getByRole("button", { name: "Commit", exact: true }).click();
    await expect.poll(() => git(source, ["rev-parse", "HEAD"]).toString().trim()).not.toBe(first);
    expect(git(source, ["diff-tree", "--no-commit-id", "--name-only", "-r", "-z", "HEAD"]).toString().split("\0").filter(Boolean)).toEqual([files[0]]);
    expect(git(source, ["ls-files", "--stage", "-z", "--", "other.txt"])).toEqual(unrelated);
    // The Crab staging section commits chunks only. The normal composer owns
    // the remaining staged LFS edit, so explicitly unstage the sibling first.
    await primary().getByRole("button", { name: "Git", exact: true }).click();
    await page.getByRole("button", { name: "Changes", exact: true }).click();
    await page.getByText("other.txt", { exact: true }).and(page.locator(":visible")).first().hover();
    await page.getByRole("button", { name: "Unstage other.txt", exact: true }).click();
    await page.getByRole("textbox", { name: "Commit subject", exact: true }).fill("Publish the LFS edit");
    const crabCommit = git(source, ["rev-parse", "HEAD"]).toString();
    await page.getByRole("button", { name: "Commit staged changes", exact: true }).click();
    await expect.poll(() => git(source, ["rev-parse", "HEAD"]).toString()).not.toBe(crabCommit);
    const second = git(source, ["rev-parse", "HEAD"]).toString().trim();
    expect(git(source, ["diff-tree", "--no-commit-id", "--name-only", "-r", "-z", "HEAD"]).toString().split("\0").filter(Boolean)).toEqual([files[1]]);
    await page.getByText("other.txt", { exact: true }).and(page.locator(":visible")).first().hover();
    await page.getByRole("button", { name: "Stage other.txt", exact: true }).click();
    await expect.poll(() => git(source, ["ls-files", "--stage", "-z", "--", "other.txt"]).toString()).toBe(unrelated.toString());
    await primary().getByRole("button", { name: "Large Files", exact: true }).click();
    await page.getByRole("button", { name: "Track & Stage", exact: true }).click();
    await page.getByRole("toolbar", { name: "Large Files", exact: true }).getByRole("button", { name: "Push", exact: true }).click();
    await page.getByRole("button", { name: /^Push(?: \d+ commits?)? to origin$/ }).click();
    await expect(page.getByText("Push complete", { exact: true })).toBeVisible({ timeout: 40_000 });
    const newXorbs = [...xorbs()].filter(([key]) => !firstXorbs.has(key));
    const storedAddedBytes = newXorbs.reduce((sum, [, bytes]) => sum + bytes, 0);
    expect(storedAddedBytes).toBeGreaterThan(0);
    expect(storedAddedBytes).toBeLessThan(content.length * .2);
    writeFileSync(test.info().outputPath("xorb-dedup-proof.json"), JSON.stringify({ originalBytes: content.length, editedBytes: 4096, metrics, newXorbs, storedAddedBytes }));
    await page.getByRole("button", { name: "Done", exact: true }).click();

    await openClone();
    await primary().getByRole("button", { name: "Git", exact: true }).click();
    await page.getByRole("button", { name: "Branches", exact: true }).click();
    await page.getByRole("button", { name: "Fetch all remotes", exact: true }).click();
    await expect.poll(() => git(clone, ["rev-parse", "origin/main"]).toString().trim(), { timeout: 30_000 }).toBe(second);
    await page.getByRole("button", { name: "Pull main", exact: true }).click();
    await page.getByRole("menuitemradio", { name: "Fast-forward only", exact: true }).click();
    await expect(page.getByRole("menu")).toHaveCount(0);
    await expect.poll(() => git(clone, ["rev-parse", "HEAD"]).toString().trim(), { timeout: 30_000 }).toBe(second);
    for (const file of files) expect(git(clone, ["show", `HEAD:${file}`])).toEqual(git(source, ["show", `HEAD:${file}`]));
    await primary().getByRole("button", { name: "Large Files", exact: true }).click();
    await page.getByRole("button", { name: "Hydrate", exact: true }).last().click();
    await page.getByRole("button", { name: /^Hydrate 2 files/ }).click();
    for (const file of files) await expect.poll(() => digest(readFileSync(path.join(clone, file))), { timeout: 40_000 }).toBe(digest(edited));
    expect(git(clone, ["status", "--porcelain", "--", ...files]).length).toBe(0);
    expect(git(source, ["ls-files", "--stage", "-z", "--", "other.txt"])).toEqual(unrelated);
    await page.screenshot({ path: test.info().outputPath("ui-lifecycle-pulled-edit.png") });

    const beforeRenameXorbs = xorbs();
    const renamed = "models/archive/renamed model[2].bin";
    mkdirSync(path.dirname(path.join(source, renamed)), { recursive: true });
    renameSync(path.join(source, files[0]), path.join(source, renamed));
    rmSync(path.join(source, files[1]));
    await openSource();
    await primary().getByRole("button", { name: "Large Files", exact: true }).click();
    await page.getByRole("button", { name: "Track & Stage", exact: true }).click();
    await page.getByText(path.basename(renamed), { exact: true }).and(page.locator(":visible")).locator("../..").getByRole("checkbox").check();
    await page.getByRole("button", { name: "Track 1 file", exact: true }).click();
    await page.getByRole("button", { name: "Track 1 file", exact: true }).click();
    await expect(page.getByText("Ready to commit", { exact: true })).toBeVisible();
    await page.getByRole("textbox", { name: "Commit message for tracked files", exact: true }).fill("Track the renamed large file");
    await page.getByRole("button", { name: "Commit", exact: true }).click();
    await expect(page.getByText(/^Committed/)).toBeVisible();
    expect(git(source, ["show", `HEAD:${renamed}`])).toEqual(git(source, ["show", `${second}:${files[0]}`]));
    expect(git(source, ["ls-files", "--stage", "-z", "--", "other.txt"])).toEqual(unrelated);
    await page.getByRole("button", { name: "Skip push — I'll push later", exact: true }).click();
    await primary().getByRole("button", { name: "Git", exact: true }).click();
    await page.getByRole("button", { name: "Changes", exact: true }).click();
    for (const file of files) {
      await page.getByText(file, { exact: true }).and(page.locator(":visible")).first().hover();
      await page.getByRole("button", { name: `Stage ${file}`, exact: true }).click();
      await expect.poll(() => git(source, ["ls-files", "--stage", "--", file]).length).toBe(0);
    }
    await expect(page.getByRole("button", { name: /Staged for Commit\s*3/ })).toBeVisible();
    await page.getByText("other.txt", { exact: true }).and(page.locator(":visible")).first().hover();
    await page.getByRole("button", { name: "Unstage other.txt", exact: true }).click();
    await page.getByRole("textbox", { name: "Commit subject", exact: true }).fill("Remove the previous large-file paths");
    const renamedCommit = git(source, ["rev-parse", "HEAD"]).toString();
    await page.getByRole("button", { name: "Commit staged changes", exact: true }).click();
    await expect.poll(() => git(source, ["rev-parse", "HEAD"]).toString()).not.toBe(renamedCommit);
    const third = git(source, ["rev-parse", "HEAD"]).toString().trim();
    expect(git(source, ["diff-tree", "--no-commit-id", "--name-only", "-r", "-z", "HEAD"]).toString().split("\0").filter(Boolean).sort()).toEqual([...files].sort());
    await page.getByText("other.txt", { exact: true }).and(page.locator(":visible")).first().hover();
    await page.getByRole("button", { name: "Stage other.txt", exact: true }).click();
    await expect.poll(() => git(source, ["ls-files", "--stage", "-z", "--", "other.txt"]).toString()).toBe(unrelated.toString());
    await primary().getByRole("button", { name: "Large Files", exact: true }).click();
    await page.getByRole("toolbar", { name: "Large Files", exact: true }).getByRole("button", { name: "Push", exact: true }).click();
    await page.getByRole("button", { name: /^Push(?: \d+ commits?)? to origin$/ }).click();
    await expect(page.getByText("Push complete", { exact: true })).toBeVisible({ timeout: 40_000 });
    expect([...xorbs()].sort()).toEqual([...beforeRenameXorbs].sort());
    await page.getByRole("button", { name: "Done", exact: true }).click();
    await openClone();
    await primary().getByRole("button", { name: "Git", exact: true }).click();
    await page.getByRole("button", { name: "Branches", exact: true }).click();
    await page.getByRole("button", { name: "Fetch all remotes", exact: true }).click();
    await expect.poll(() => git(clone, ["rev-parse", "origin/main"]).toString().trim(), { timeout: 30_000 }).toBe(third);
    await page.getByRole("button", { name: "Pull main", exact: true }).click();
    git(clone, ["branch", "menu-refresh-proof"]);
    await expect(page.getByText("menu-refresh-proof", { exact: true }).and(page.locator(":visible"))).toBeVisible();
    await page.screenshot({ path: test.info().outputPath("pull-menu-survives-refresh.png") });
    await page.getByRole("menuitemradio", { name: "Fast-forward only", exact: true }).click();
    await expect(page.getByRole("menu")).toHaveCount(0);
    await expect.poll(() => git(clone, ["rev-parse", "HEAD"]).toString().trim(), { timeout: 30_000 }).toBe(third);
    for (const file of files) expect(existsSync(path.join(clone, file))).toBe(false);
    expect(readFileSync(path.join(clone, renamed))).toEqual(git(source, ["show", `HEAD:${renamed}`]));
    const renamedIndex = git(clone, ["ls-files", "--stage", "-z"]);
    rmSync(path.join(clone, "models"), { recursive: true });
    await primary().getByRole("button", { name: "Large Files", exact: true }).click();
    await page.getByRole("button", { name: "Hydrate", exact: true }).last().click();
    await expect(page.getByRole("button", { name: /^Hydrate 1 file/ })).toBeEnabled();
    await page.getByRole("button", { name: /^Hydrate 1 file/ }).click();
    await expect(page.getByRole("main").getByText(`Hydrated ${renamed}`, { exact: true })).toBeVisible({ timeout: 40_000 });
    expect(digest(readFileSync(path.join(clone, renamed)))).toBe(digest(edited));
    expect(git(clone, ["status", "--porcelain", "--", ...files, renamed]).length).toBe(0);
    expect(git(clone, ["ls-files", "--stage", "-z"])).toEqual(renamedIndex);
    expect(git(source, ["ls-files", "--stage", "-z", "--", "other.txt"])).toEqual(unrelated);
    await page.screenshot({ path: test.info().outputPath("ui-lifecycle-renamed-and-removed.png") });

    // Restore a staged LFS pointer into another absent directory tree. The
    // deleted original remains absent, and hydration must preserve this index.
    const stagedLfs = "restore/deep/previous-lfs.bin";
    const previousLfs = git(clone, ["rev-parse", `${second}:${files[1]}`]).toString().trim();
    writeFileSync(path.join(clone, ".gitattributes"), `${stagedLfs} filter=lfs -text\n`, { flag: "a" });
    git(clone, ["add", "--", ".gitattributes"]);
    git(clone, ["update-index", "--add", "--cacheinfo", "100644", previousLfs, stagedLfs]);
    const stagedIndex = git(clone, ["ls-files", "--stage", "-z"]);
    await page.getByRole("button", { name: "Refresh hydration status", exact: true }).click();
    await expect(page.getByRole("button", { name: /^Hydrate 1 file/ })).toBeEnabled();
    await page.getByRole("button", { name: /^Hydrate 1 file/ }).click();
    await expect(page.getByRole("main").getByText(`Hydrated ${stagedLfs}`, { exact: true })).toBeVisible({ timeout: 40_000 });
    expect(digest(readFileSync(path.join(clone, stagedLfs)))).toBe(digest(edited));
    expect(git(clone, ["ls-files", "--stage", "-z"])).toEqual(stagedIndex);
    git(clone, ["diff", "--exit-code", "--", stagedLfs]);
    for (const file of files) expect(existsSync(path.join(clone, file))).toBe(false);
    await page.screenshot({ path: test.info().outputPath("ui-lifecycle-missing-parent-restored.png") });
  } catch (error) {
    failed = true;
    if (application) {
      const page = await application.firstWindow();
      await page.screenshot({ path: test.info().outputPath("ui-lifecycle-failure.png") });
      writeFileSync(test.info().outputPath("ui-lifecycle-failure.txt"), await page.locator("body").innerText());
    }
    throw error;
  } finally {
    await application?.close();
    if (!failed) rmSync(root, { recursive: true, force: true });
    else writeFileSync(test.info().outputPath("fixture-root.txt"), root);
  }
});
