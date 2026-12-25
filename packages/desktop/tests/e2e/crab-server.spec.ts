import { desktopApp, type NativeApplication } from "./native-app";
import { expect, test } from "@playwright/test";
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { delimiter, join } from "node:path";
import { pathToFileURL } from "node:url";
import { call, packagedExecutable } from "./packaged-app";

test("Crab Server clones into Files and syncs the local checkout from Git", async () => {
  test.setTimeout(120_000);
  const root = mkdtempSync(join(tmpdir(), "crab-server-"));
  const source = join(root, "source");
  const bare = join(root, "project.git");
  const checkout = join(root, "project");
  const url = "https://git.example.invalid/team/project.git";
  const env = {
    ...process.env, HOME: root, USERPROFILE: root, GIT_CONFIG_NOSYSTEM: "1",
    GIT_CONFIG_GLOBAL: join(root, "gitconfig"), GIT_TERMINAL_PROMPT: "0",
  };
  const git = (cwd: string, ...args: string[]) =>
    execFileSync("git", args, { cwd, env, encoding: "utf8", stdio: "pipe" }).trim();
  let app: NativeApplication | undefined;
  try {
    // A disposable Git transport keeps this smoke test offline on every OS.
    git(root, "config", "--global", "url." + pathToFileURL(bare).href + ".insteadOf", url);
    git(root, "config", "--global", "user.name", "Desktop");
    git(root, "config", "--global", "user.email", "desktop@example.invalid");
    git(root, "init", "--initial-branch=main", source);
    writeFileSync(join(source, "note.txt"), "initial");
    git(source, "add", "note.txt");
    git(source, "commit", "-m", "Initial");
    git(root, "clone", "--bare", source, bare);

    for (const tool of ["git", "git-lfs"]) {
      writeFileSync(join(root, tool), "#!/bin/sh\nexit 99\n", { mode: 0o755 });
    }
    app = await desktopApp.launch({ executablePath: packagedExecutable(), args: ["--user-data-dir=" + join(root, "profile")], env: { ...env, PATH: root + delimiter + process.env.PATH } });
    const page = await app.firstWindow();
    const button = (name: string) => page.getByRole("button", { name, exact: true });
    await button("Skip").click();
    await button("No thanks").click();
    // The window opens before the native sidecar. Wait for Git operations
    // to be available before checking the signed-out clone error.
    await expect.poll(async () => {
      try { return (await call(page, "ping", {})).pong; } catch { return undefined; }
    }, { timeout: 40_000 }).toBeTruthy();
    const runtime = await app.evaluate(() => ({ resources: process.cwd(), path: process.env.PATH }));
    const bin = join(runtime.resources, "agent", "git", "bin");
    expect(runtime.path?.split(delimiter).slice(0, 2)).toEqual([join(runtime.resources, "agent"), bin]);
    await expect(button("Crab Server")).toHaveCount(0);
    await button("Clone Repository").click();
    await button("Crab Server").click();
    await page.getByLabel("Repository URL").fill(url);
    await page.getByPlaceholder("/path/to/parent/project").fill(checkout);
    const pointers = page.getByRole("checkbox", { name: /Keep Git LFS/ });
    await pointers.check();
    await button("Clone").click();
    await expect(page.getByText(/Sign in to Crab Server before cloning/).first()).toBeVisible();
    await pointers.uncheck();
    await button("Clone").click();
    await expect(button("Repository overview")).toContainText("project", { timeout: 40_000 });
    const primary = page.getByRole("navigation", { name: "Primary" });
    await expect(primary.getByRole("button", { name: "Files", exact: true })).toHaveAttribute("aria-pressed", "true");
    expect(git(checkout, "config", "--get", "remote.origin.url")).toBe(url);
    await primary.getByRole("button", { name: "Git", exact: true }).click();
    const sync = async (label: string) => {
      await page.keyboard.press(process.platform === "darwin" ? "Meta+Shift+P" : "Control+Shift+P");
      const dialog = page.getByRole("dialog", { name: "Command palette" });
      await dialog.getByRole("combobox").fill(label);
      await dialog.getByRole("option").filter({ has: page.getByText(label, { exact: true }) }).click();
    };

    writeFileSync(join(source, "note.txt"), "upstream");
    git(source, "commit", "-am", "Upstream edit");
    git(source, "push", bare, "main");
    await sync("Git: Fetch");
    await expect.poll(() => git(checkout, "rev-parse", "origin/main")).toBe(git(source, "rev-parse", "HEAD"));
    expect(readFileSync(join(checkout, "note.txt"), "utf8")).toBe("initial");
    await sync("Git: Pull");
    await expect.poll(() => readFileSync(join(checkout, "note.txt"), "utf8")).toBe("upstream");
    writeFileSync(join(checkout, "note.txt"), "local");
    git(checkout, "commit", "-am", "Local edit");
    await sync("Git: Push");
    const preview = page.getByRole("alertdialog", { name: "Push to origin/main?" });
    await expect(preview).toContainText("Local edit");
    await expect(preview).toContainText("note.txt");
    expect(git(bare, "rev-parse", "main")).toBe(git(source, "rev-parse", "HEAD"));
    await preview.getByRole("button", { name: "Confirm" }).click();
    await expect.poll(() => git(bare, "rev-parse", "main")).toBe(git(checkout, "rev-parse", "HEAD"));
    expect(app.windows()).toHaveLength(1);

    // An empty global LFS configuration must still stage a pointer. A failing
    // PATH entry makes accidental reliance on the host's git-lfs visible.
    const globalBefore = readFileSync(env.GIT_CONFIG_GLOBAL);
    const payload = Buffer.alloc(4096, 42);
    const oid = createHash("sha256").update(payload).digest("hex");
    writeFileSync(join(checkout, ".gitattributes"), "*.bin filter=lfs -text\n");
    writeFileSync(join(checkout, "model.bin"), payload);
    await call(page, "open_local", { repo_id: "lfs-stage", path: checkout });
    await call(page, "git_add_paths", { repo_id: "lfs-stage", paths: ["model.bin"] });
    expect(git(checkout, "show", ":model.bin")).toContain("oid sha256:" + oid);
    expect(readFileSync(join(checkout, ".git", "lfs", "objects", oid.slice(0, 2), oid.slice(2, 4), oid))).toEqual(payload);
    expect(readFileSync(env.GIT_CONFIG_GLOBAL)).toEqual(globalBefore);
  } finally {
    await app?.close();
    rmSync(root, { recursive: true, force: true });
  }
});
