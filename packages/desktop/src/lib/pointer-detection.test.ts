import assert from "node:assert/strict";
import { parsePatch } from "./parse-patch";
import { pointerChange, pointerKindLabel, pointerVersion } from "./pointer-detection";

const crab = "version https://crab.build/spec/v1";
const lfs = "version https://git-lfs.github.com/spec/v1";
const hash = "1".repeat(64);
const patch = (body: string, header = "@@ -1,3 +1,3 @@") => {
  const parsed = parsePatch(`diff --git a/file b/file\n--- a/file\n+++ b/file\n${header}\n${body}\n`);
  return pointerChange(parsed.files[0].hunks[0]);
};

for (const [version, kind] of [
  [crab, "crab"], ["version https://crab.dev/spec/v1", "crab"],
  [lfs, "lfs"], ["version http://git-media.io/v/2", "lfs"], ["version https://hawser.github.com/spec/v1", "lfs"],
] as const) {
  const id = kind === "crab" ? "file-hash " : "oid sha256:";
  assert.equal(pointerVersion(version), kind);
  assert.equal(patch(`+${version}\n+${id}${hash}\n+size 32`, "@@ -0,0 +1,3 @@"), kind);
  assert.equal(patch(`-${version}\n-${id}${hash}\n-size 32`, "@@ -1,3 +0,0 @@"), kind);
  assert.equal(patch(` ${version}\n ${id}${hash}\n-size 32\n+size 33`), kind);
}

assert.equal(patch(`-${lfs}\n-oid sha256:${hash}\n+${crab}\n+file-hash ${hash}\n size 32`), "crab");
assert.equal(patch(`-previous\n+${lfs}\n+oid sha256:${hash}\n+size 32`, "@@ -1 +1,3 @@"), "lfs");
assert.equal(patch(` Documentation\n-${lfs}\n+${crab}\n Example`), null);
assert.equal(patch(`-${lfs}\n+${crab}`, "@@ -42 +42 @@"), null);
assert.equal(patch(`-Read crab.dev/v1\n+Docs: ${lfs}`, "@@ -1 +1 @@"), null);
assert.equal(pointerChange(), null);
assert.equal(pointerKindLabel("crab"), "Crab pointer");
assert.equal(pointerKindLabel("lfs"), "LFS pointer");
assert.equal(pointerKindLabel(null), "Pointer");
