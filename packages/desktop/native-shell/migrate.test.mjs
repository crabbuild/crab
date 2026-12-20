import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { ClassicLevel } from "classic-level";
import { migrateDesktop } from "./migrate.mjs";

test("default profile imports only supported preferences and missing SSH profiles once", async t => {
  const home = mkdtempSync(path.join(os.tmpdir(), "crab-import-test-"));
  t.after(() => rmSync(home, { recursive: true, force: true }));
  t.mock.method(os, "homedir", () => home);
  for (const key of ["APPDATA", "XDG_CONFIG_HOME"]) {
    const previous = process.env[key];
    process.env[key] = home;
    t.after(() => {
      if (previous === undefined) delete process.env[key];
      else process.env[key] = previous;
    });
  }
  const profile = path.join(home, ".crab", "desktop", "native");
  mkdirSync(profile, { recursive: true });
  const base = process.platform === "darwin" ? path.join(home, "Library", "Application Support") : home;
  const db = new ClassicLevel(path.join(base, "crab-desktop", "Local Storage", "leveldb"), { valueEncoding: "buffer" });
  const settings = path.join(profile, "renderer.json");
  const ssh = path.join(profile, "ssh-profiles.json");
  const existing = { id: "jump", host: "new.invalid", username: "test" };
  const remote = { id: "work", host: "work.invalid", username: "test", jumpHostId: "jump" };
  const font = JSON.stringify({ fontFamily: "字体" });
  const key = "_file://\x00\x01crab.termFont";
  const encoded = Buffer.concat([Buffer.of(0), Buffer.from(font, "utf16le")]);
  try {
    await db.put(key, encoded);
    await db.put("_file://\x00\x01crab.termScheme", Buffer.from("\x01old"));
    await db.put("_file://\x00\x01unrelated", Buffer.from("\x01other"));
    writeFileSync(settings, JSON.stringify({ "crab.termScheme": "native" }));
    writeFileSync(ssh, JSON.stringify([existing]));
    writeFileSync(path.join(profile, "../ssh-profiles.json"), JSON.stringify([{ ...existing, host: "old.invalid" }, remote]));
    await migrateDesktop(home);
    assert.equal(existsSync(path.join(home, "renderer.json")), false);
    await migrateDesktop(profile);
    assert.deepEqual(JSON.parse(readFileSync(settings)), { "crab.termScheme": "native", "crab.termFont": font });
    assert.deepEqual(JSON.parse(readFileSync(ssh)), [existing, remote]);
    assert.deepEqual(await db.get(key), encoded);
    rmSync(ssh);
    rmSync(settings);
    await migrateDesktop(profile);
    assert.equal(existsSync(ssh) || existsSync(settings), false);
  } finally { await db.close(); }
});
