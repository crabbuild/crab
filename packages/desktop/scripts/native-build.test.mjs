import test from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, mkdir, writeFile, readFile, rm, symlink } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { createHash } from "node:crypto";
import { gitDigest, stageGit } from "./git.mjs";
import { stageGitLfs } from "./git-lfs.mjs";
import verifyNative from "./verify-native.cjs";
import configureUpdater from "./configure-updater.cjs";
import { createRequire } from "node:module";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { parse } from "yaml";

const require = createRequire(import.meta.url);
const { Platform } = require("app-builder-lib");

for (const [platform, os, arch, index] of [["darwin", "mac", "arm64", 3], ["linux", "linux", "x64", 1], ["win32", "win", "x64", 1]]) {
  test(`packaging validates the complete ${platform} runtime`, async t => {
    const root = await mkdtemp(path.join(tmpdir(), "crab-runtime-"));
    t.after(() => rm(root, { recursive: true, force: true }));
    const directory = path.join(root, "resources", "native", `${os}-${arch}`);
    await mkdir(directory, { recursive: true });
    const extension = platform === "win32" ? ".exe" : "";
    const hashes = {};
    const binaries = ["crab", "crab-desktop-agent", "crab-nfs-mount", "git-lfs"];
    if (platform === "win32") binaries.push("git-remote-crab");
    for (const name of binaries) {
      const bytes = Buffer.from(`${name} ${platform} ${arch}`);
      await writeFile(path.join(directory, `${name}${extension}`), bytes, { mode: 0o755 });
      hashes[`${name}${extension}`] = createHash("sha256").update(bytes).digest("hex");
    }
    if (platform !== "win32") {
      if (process.platform === "win32") {
        // Windows test hosts may lack permission to create the simulated POSIX link.
        t.mock.method(require("node:fs"), "readlinkSync", () => "crab");
      } else {
        await symlink("crab", path.join(directory, "git-remote-crab"));
      }
    }
    const license = "fixture license";
    await writeFile(path.join(directory, "git-lfs-LICENSE.md"), license);
    hashes["git-lfs-LICENSE.md"] = createHash("sha256").update(license).digest("hex");
    const git = path.join(directory, "git");
    const archive = "source/git-2.56.1.tar.xz";
    const tools = ["bin/git", "bin/git-upload-pack", "bin/git-receive-pack", "libexec/git-core/git-remote-http", "libexec/git-core/git-remote-https"];
    const files = [
      ...tools.map(name => name + extension), "libexec/git-core/git-submodule", "share/git-core/templates/info/exclude",
      archive, "COPYING", "README.md", "source/Apache-2.0.txt", "source/build-git.sh",
    ];
    if (platform === "darwin") files.push("libexec/git-core/git-credential-osxkeychain");
    if (platform === "win32") files.push(
      "libexec/git-core/git-credential-wincred.exe", "bin/sh.exe", "busybox-LICENSE", "zlib-LICENSE", "curl-COPYING",
      "source/busybox-w32.tar.gz", "source/zlib-1.4.tar.gz", "source/curl-8.24.0.tar.xz",
    );
    for (const file of files) {
      await mkdir(path.dirname(path.join(git, file)), { recursive: true });
      await writeFile(path.join(git, file), file, { mode: 0o755 });
    }
    hashes.git = gitDigest(git, platform);
    await writeFile(path.join(directory, "runtime.json"), JSON.stringify({ version: "2.0.0", platform, arch, hashes }));
    const context = { arch: index, electronPlatformName: platform, packager: { projectDir: root, appInfo: { version: "2.0.0" } } };
    await verifyNative(context);
    for (const file of [archive, "COPYING", "source/build-git.sh", `bin/git${extension}`]) {
      await rm(path.join(git, file));
      await assert.rejects(verifyNative(context), /Missing Git runtime file/);
      await writeFile(path.join(git, file), "changed", { mode: 0o755 });
      await assert.rejects(verifyNative(context), /checksum mismatch: git/);
      await writeFile(path.join(git, file), file, { mode: 0o755 });
    }
    for (const file of [`git-lfs${extension}`, "git-lfs-LICENSE.md"]) {
      const original = await readFile(path.join(directory, file));
      await writeFile(path.join(directory, file), "stale");
      await assert.rejects(verifyNative(context), /checksum mismatch: git-lfs/);
      await writeFile(path.join(directory, file), original);
    }
    if (platform === "win32") {
      await writeFile(path.join(directory, "git-remote-crab.exe"), "stale launcher");
      await assert.rejects(verifyNative(context), /checksum mismatch: git-remote-crab/);
    } else if (process.platform !== "win32") {
      const helper = path.join(directory, "git-remote-crab");
      await rm(helper);
      await symlink("crab-desktop-agent", helper);
      await assert.rejects(verifyNative(context), /must link to the bundled CLI/);
      await rm(helper);
      await symlink("crab", helper);
    }
    await writeFile(path.join(directory, `crab${extension}`), "stale CLI");
    await assert.rejects(verifyNative(context), /checksum mismatch/);
  });
}

test("packaging keeps native prebuilds only for the target and omits build inputs", async () => {
  const { getNodeModuleFileMatcher } = require("app-builder-lib/out/fileMatcher");
  const config = parse(await readFile(new URL("../electron-builder.yml", import.meta.url), "utf8"));
  const root = fileURLToPath(new URL("../", import.meta.url));
  const targets = ["darwin-arm64", "darwin-x64", "linux-arm64", "linux-x64", "win32-x64"];
  for (const target of targets) {
    const [platform, arch] = target.split("-");
    const expand = value => value.replaceAll("${platform}", platform).replaceAll("${arch}", arch);
    const matcher = getNodeModuleFileMatcher(root, "", expand, {}, { config, debugLogger: { isEnabled: false } });
    const filter = matcher.createFilter();
    const includes = file => filter(path.join(root, "node_modules", file), { isDirectory: () => false });
    for (const candidate of [...targets, "win32-arm64", "linuxmusl-x64", "linuxmusl-arm64"]) {
      assert.equal(includes(`better-sqlite3/prebuilds/${candidate}.node`), target === candidate, target);
      assert.equal(includes(`node-pty/prebuilds/${candidate}/pty.node`), target === candidate, target);
    }
    assert.ok(includes("node-pty/build/Release/pty.node"));
    assert.ok(includes("better-sqlite3/lib/binding.js"));
    assert.ok(!includes("better-sqlite3/deps/sqlite3/sqlite3.c"));
    assert.ok(!includes("better-sqlite3/src/better_sqlite3.cpp"));
    assert.ok(!includes("typescript-language-server/lib/cli.mjs.map"));
  }
});

test("rejects mismatched Git and Git LFS archives before extraction", async t => {
  const directory = await mkdtemp(path.join(tmpdir(), "crab-lfs-"));
  t.after(() => rm(directory, { recursive: true, force: true }));
  t.mock.method(globalThis, "fetch", async () => new Response("unexpected archive"));
  await assert.rejects(stageGit(directory), /checksum mismatch: .*git-2/);
  await assert.rejects(stageGitLfs(directory), /checksum mismatch: .*git-lfs/);
});

for (const platform of [Platform.MAC, Platform.WINDOWS, Platform.LINUX]) {
  for (const channel of ["latest", "alpha"]) {
    test(`${platform.name} directory package retains ${channel} update configuration`, async t => {
      const root = await mkdtemp(path.join(tmpdir(), "crab-update-config-"));
      t.after(() => rm(root, { recursive: true, force: true }));
      const config = parse(await readFile(new URL("../electron-builder.yml", import.meta.url), "utf8"));
      assert.equal(config.afterPack, "scripts/configure-updater.cjs");
      const publish = { ...config.publish, channel };
      const packager = {
        config: { ...config, publish }, platform, platformSpecificBuildOptions: {},
        info: { config }, appInfo: { updaterCacheDirName: "crab-desktop-updater" },
        expandMacro: value => value, getResourcesDir: () => root,
        isForceCodeSigningVerification: true,
        signingManager: { value: Promise.resolve({ computedPublisherName: { value: Promise.resolve(["Crab"]) } }) },
      };
      await configureUpdater({ arch: 1, appOutDir: root, packager });
      const actual = parse(await readFile(path.join(root, "app-update.yml"), "utf8"));
      assert.deepEqual(actual, {
        ...publish, updaterCacheDirName: "crab-desktop-updater",
        ...(platform === Platform.WINDOWS ? { publisherName: ["Crab"] } : {}),
      });
    });
  }
}

test("plain Node SSH sessions do not initialize Electron power APIs", () => {
  const manager = fileURLToPath(new URL("../dist-electron/ssh-manager.cjs", import.meta.url));
  const electron = require.resolve("electron");
  // Electron's Node entry can synchronously install its binary. Observe the
  // real compiled constructor without making this regression download it.
  execFileSync(process.execPath, ["-e", `
    const assert = require("node:assert/strict");
    let reads = 0;
    const exports = Object.defineProperty({}, "powerMonitor", { get() {
      reads += 1;
      throw new Error("Electron API unavailable in plain Node");
    } });
    require.cache[process.argv[2]] = { exports, loaded: true };
    const { SshSessionManager } = require(process.argv[1]);
    new SshSessionManager(async () => {});
    assert.equal(reads, 0);
  `, manager, electron], { env: { ...process.env, ELECTRON_RUN_AS_NODE: "1" } });
});
