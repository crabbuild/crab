import assert from "node:assert/strict";
import { createHash, generateKeyPairSync, sign } from "node:crypto";
import { mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import test from "node:test";
import { checkRelease, downloadRelease, installerSuffix, installRelease, selectRelease } from "./updates.mjs";

const suffix = "mac-arm64.zip";
const sums = "SHA256SUMS-desktop.txt";
const bytes = Buffer.from("test archive");
const hash = createHash("sha256").update(bytes).digest("hex");
function release(version) {
  const name = "Crab-" + version + "-" + suffix;
  return { tag_name: "v" + version, prerelease: version.includes("-"),
    assets: [{ name, size: bytes.length }, { name: sums }, { name: sums + ".sig" }] };
}

test("selects native installers by architecture and installation type", () => {
  assert.equal(installerSuffix("darwin", "arm64"), suffix);
  assert.equal(installerSuffix("darwin", "x64"), "mac-x64.zip");
  assert.equal(installerSuffix("linux", "x64", "/opt/Crab.AppImage"), "linux-x86_64.AppImage");
  assert.equal(installerSuffix("linux", "x64"), "linux-amd64.deb");
  assert.equal(installerSuffix("win32", "x64"), "win-x64.exe");
  assert.equal(installerSuffix("linux", "arm64"), undefined);
});

test("ignores draft, CLI-only, unsigned, malformed and incompatible releases", () => {
  const feed = [{ ...release("9.0.0"), draft: true }, { tag_name: "v9.1.0", assets: [] },
    { ...release("8.0.0"), assets: release("8.0.0").assets.slice(0, 2) }, release("9.0.0/other"),
    release("3.0.0-alpha.12"), release("3.0.0-beta.10"), release("3.0.0-beta.2"), release("2.10.0"), release("2.9.1")];
  assert.equal(selectRelease(feed, "2.0.0", suffix)?.version, "2.10.0");
  assert.equal(selectRelease(feed, "2.10.0", suffix), undefined);
  assert.equal(selectRelease(feed, "3.0.0-alpha.1", suffix)?.version, "3.0.0-beta.10");
  assert.equal(selectRelease(feed, "3.0.0-rc.1", suffix), undefined);
  assert.equal(selectRelease(feed, "2.0.0", "mac-x64.zip"), undefined);
  assert.equal(selectRelease([release("3.0.0")], "3.0.0-rc.2", suffix)?.version, "3.0.0");
});

function fixture(t) {
  const profile = mkdtempSync(path.join(tmpdir(), "crab-updates-"));
  t.after(() => rmSync(profile, { recursive: true, force: true }));
  const { privateKey, publicKey } = generateKeyPairSync("ed25519");
  const key = publicKey.export({ type: "spki", format: "pem" });
  const latest = release("2.0.1");
  const file = latest.assets[0].name;
  const checksums = Buffer.from(hash + "  " + file + "\n");
  const assets = { [file]: bytes, [sums]: checksums, [sums + ".sig"]: sign(null, checksums, privateKey) };
  t.mock.method(globalThis, "fetch", async url => {
    if (url === "https://api.github.com/repos/crabbuild/crab/releases?per_page=20") return Response.json([latest]);
    assert.ok(url.startsWith("https://github.com/crabbuild/crab/releases/download/v2.0.1/"));
    return new Response(assets[path.basename(url)]);
  });
  const { signal } = new AbortController();
  return { check: () => checkRelease("2.0.0", suffix, key, signal), assets, file, profile, signal };
}

test("only a signed matching installer is staged and it is rechecked before installation", async t => {
  const { check, profile, signal } = fixture(t);
  const progress = [];
  const candidate = await check();
  const staged = await downloadRelease(candidate, profile, signal, value => progress.push(value));
  assert.deepEqual(readFileSync(staged), bytes);
  assert.equal(progress.at(-1), 100);
  writeFileSync(staged, "changed");
  await assert.rejects(installRelease(staged, candidate.hash, "unused"), /checksum/);
});

test("rejects a modified checksum list before offering a download", async t => {
  const { check, assets } = fixture(t);
  assets[sums][0] ^= 1;
  await assert.rejects(check(), /signature/);
});

for (const [reason, body] of [["short", bytes.subarray(1)], ["oversized", Buffer.alloc(bytes.length + 1)], ["invalid", Buffer.alloc(bytes.length)]]) {
  test("removes " + reason + " downloads", async t => {
    const { check, profile, assets, file, signal } = fixture(t);
    assets[file] = body;
    await assert.rejects(downloadRelease(await check(), profile, signal, () => {}), /installer/i);
    assert.deepEqual(readdirSync(path.join(profile, "updates")), []);
  });
}
