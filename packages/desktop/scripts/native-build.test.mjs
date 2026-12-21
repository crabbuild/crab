import test from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, mkdir, writeFile, readFile, rm, symlink } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { createHash } from "node:crypto";
import { gitDigest, linkGitHelpers, stageGit } from "./git.mjs";
import { stageGitLfs } from "./git-lfs.mjs";
import verifyNative from "./verify-native.cjs";
import { includeModuleFile } from "../native-shell/files.mjs";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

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
    const tools = ["bin/git", "bin/git-upload-pack", "bin/git-receive-pack", "bin/git-upload-archive", "libexec/git-core/git-remote-http", "libexec/git-core/git-remote-https"];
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
    if (platform !== "win32" && process.platform !== "win32") {
      assert.throws(() => linkGitHelpers(git), /Distinct Git helper/);
      for (const name of ["git-upload-pack", "git-receive-pack", "git-upload-archive"]) {
        await writeFile(path.join(git, "bin", name), "bin/git");
      }
      await writeFile(path.join(git, "libexec/git-core/git-remote-https"), "libexec/git-core/git-remote-http");
    }
    hashes.git = gitDigest(git, platform);
    await writeFile(path.join(directory, "runtime.json"), JSON.stringify({ version: "2.0.0", platform, arch, hashes }));
    const verify = () => verifyNative.verifyRuntime(directory, platform, arch, "2.0.0");
    await verify();
    for (const file of [archive, "COPYING", "source/build-git.sh", `bin/git${extension}`]) {
      await rm(path.join(git, file));
      await assert.rejects(verify(), /Missing Git runtime file/);
      await writeFile(path.join(git, file), "changed", { mode: 0o755 });
      await assert.rejects(verify(), /checksum mismatch: git/);
      await writeFile(path.join(git, file), file, { mode: 0o755 });
    }
    for (const file of [`git-lfs${extension}`, "git-lfs-LICENSE.md"]) {
      const original = await readFile(path.join(directory, file));
      await writeFile(path.join(directory, file), "stale");
      await assert.rejects(verify(), /checksum mismatch: git-lfs/);
      await writeFile(path.join(directory, file), original);
    }
    if (platform === "win32") {
      await writeFile(path.join(directory, "git-remote-crab.exe"), "stale launcher");
      await assert.rejects(verify(), /checksum mismatch: git-remote-crab/);
    } else if (process.platform !== "win32") {
      linkGitHelpers(git);
      await verify();
      const upload = path.join(git, "bin/git-upload-pack");
      await rm(upload);
      await symlink("../bin/git", upload);
      assert.throws(() => gitDigest(git, platform), /Invalid Git runtime entry/);
      await rm(upload);
      await symlink("git", upload);
      const helper = path.join(directory, "git-remote-crab");
      await rm(helper);
      await symlink("crab-desktop-agent", helper);
      await assert.rejects(verify(), /must link to the bundled CLI/);
      await rm(helper);
      await symlink("crab", helper);
    }
    if (platform === "darwin") {
      for (const file of ["crab", "crab-desktop-agent", "git/bin/git"]) {
        await writeFile(path.join(directory, file), "signed " + file);
      }
      await assert.rejects(verify(), /checksum mismatch/);
      await verifyNative.recordMacSignatures(directory);
      await verify();
    }
    await writeFile(path.join(directory, `crab${extension}`), "stale CLI");
    await assert.rejects(verify(), /checksum mismatch/);
  });
}

test("packaging keeps native prebuilds only for the target and omits build inputs", async () => {
  const targets = ["darwin-arm64", "darwin-x64", "linux-arm64", "linux-x64", "win32-x64"];
  for (const target of targets) {
    const includes = file => includeModuleFile(file.split("/")[0], file.slice(file.indexOf("/") + 1), target);
    for (const candidate of [...targets, "win32-arm64", "linuxmusl-x64", "linuxmusl-arm64"]) {
      assert.equal(includes(`better-sqlite3/prebuilds/${candidate}.node`), target === candidate, target);
      assert.equal(includes(`node-pty/prebuilds/${candidate}/pty.node`), target === candidate, target);
    }
    assert.equal(includes("classic-level/prebuilds/darwin-x64+arm64/classic-level.node"), target.startsWith("darwin-"));
    assert.equal(includes("classic-level/prebuilds/linux-x64/classic-level.node"), target === "linux-x64");
    assert.ok(!includes("classic-level/deps/leveldb/db/db_impl.cc"));
    assert.ok(includes("node-pty/build/Release/pty.node"));
    assert.ok(!includes("node-pty/third_party"));
    assert.ok(!includes("node-pty/prebuilds/win32-x64/conpty.pdb"));
    assert.equal(includes("node-pty/prebuilds/win32-x64/conpty/conpty.dll"), target === "win32-x64");
    assert.ok(!includes("node-addon-api/napi.h"));
    assert.ok(!includes("cpu-features/deps/cpu_features/src"));
    assert.ok(includes("cpu-features/deps/cpu_features/LICENSE"));
    assert.ok(includes("cpu-features/build/Release/cpufeatures.node"));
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

test("plain Node starts SSH services without an installed GUI", () => {
  const manager = fileURLToPath(new URL("../dist-services/ssh-manager.cjs", import.meta.url));
  execFileSync(process.execPath, ["-e", "new (require(process.argv[1]).SshSessionManager)(async () => {})", manager], { timeout: 15000 });
});
