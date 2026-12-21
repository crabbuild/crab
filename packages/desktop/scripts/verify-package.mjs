import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { readdirSync, readFileSync, readlinkSync, statSync } from "node:fs";
import path from "node:path";
import { smokeTestGit } from "./git.mjs";
import verification from "./verify-native.cjs";

const resources = path.resolve(process.argv[2]);
const files = readdirSync(resources, { recursive: true }).map(file => "/" + file).map(file => file.replaceAll("\\", "/"));
assert.ok(files.includes("/dist/THIRD-PARTY-LICENSES.md"), "Missing bundled renderer licenses");
assert.ok(!files.some(file => file.endsWith(".map")), "Packaged source maps");
assert.ok(!files.includes("/node_modules/monaco-editor"), "Packaged a second copy of Monaco");
assert.ok(!files.includes("/node_modules/zstd-napi"), "Packaged the unused SSH compressor");
assert.ok(!files.includes("/node_modules/node-pty/third_party"), "Packaged extra ConPTY binaries");
const target = `${process.platform}-${process.arch}`;
assert.deepEqual(files.filter(file => file.startsWith("/node_modules/better-sqlite3/prebuilds/")), [
  `/node_modules/better-sqlite3/prebuilds/${target}.node`,
]);

const agent = path.join(resources, "agent");
const { version } = JSON.parse(readFileSync(path.join(resources, "package.json"), "utf8"));
await verification.verifyRuntime(agent, process.platform, process.arch, version);
const windows = process.platform === "win32";
const helper = path.join(agent, windows ? "git-remote-crab.exe" : "git-remote-crab");
if (windows) {
  assert.ok(statSync(helper).size < statSync(path.join(agent, "crab.exe")).size, "Packaged a second CLI");
} else {
  assert.equal(readlinkSync(helper), "crab");
  const git = path.join(agent, "git");
  for (const name of ["git-upload-pack", "git-receive-pack", "git-upload-archive"]) {
    assert.equal(readlinkSync(path.join(git, "bin", name)), "git");
  }
  assert.equal(readlinkSync(path.join(git, "libexec/git-core/git-remote-https")), "git-remote-http");
  await smokeTestGit(git);
}
// Missing arguments exercise helper dispatch without opening a remote.
const result = spawnSync(helper, [], { encoding: "utf8", timeout: 10_000 });
if (result.error) throw result.error;
assert.notEqual(result.status, 0);
assert.match(result.stderr, /CRAB-E0060/);
