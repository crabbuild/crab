import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { readdirSync, readFileSync, readlinkSync, statSync } from "node:fs";
import path from "node:path";
import verification from "./verify-native.cjs";

const resources = path.resolve(process.argv[2]);
const files = readdirSync(resources, { recursive: true }).map(file => "/" + file).map(file => file.replaceAll("\\", "/"));
assert.ok(files.includes("/dist/THIRD-PARTY-LICENSES.md"), "Missing bundled renderer licenses");
assert.ok(!files.some(file => file.endsWith(".map")), "Packaged source maps");
assert.ok(!files.includes("/node_modules/monaco-editor"), "Packaged a second copy of Monaco");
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
}
// Missing arguments exercise helper dispatch without opening a remote.
const result = spawnSync(helper, [], { encoding: "utf8", timeout: 10_000 });
if (result.error) throw result.error;
assert.notEqual(result.status, 0);
assert.match(result.stderr, /CRAB-E0060/);
