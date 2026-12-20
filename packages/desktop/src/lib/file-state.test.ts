import assert from "node:assert/strict";
import { stagingSnapshot } from "./file-state";

for (const [code, expected] of [
  ["??", "empty"], [" M", "empty"], [" D", "empty"], [" A", "empty"],
  ["A ", "full"], ["D ", "full"], ["T ", "full"], ["R ", "full"], ["C ", "full"],
  ["MM", "partial"], ["AM", "partial"], ["RM", "partial"], ["MD", "partial"],
]) {
  const path = "模型/a b/c.bin";
  const snapshot = stagingSnapshot([{ path, code }]);
  assert.equal(snapshot.states[path], expected, code);
  assert.equal(snapshot.hasConflicts, false);
  assert.deepEqual(snapshot.stagedPaths, expected === "empty" ? [] : [path]);
}

for (const code of ["DD", "AU", "UD", "UA", "DU", "AA", "UU"]) {
  const snapshot = stagingSnapshot([{ path: "conflict", code }]);
  assert.equal(snapshot.hasConflicts, true);
  assert.deepEqual(snapshot.stagedPaths, []);
}

for (const codes of [["D ", "??"], ["??", "D "]]) {
  const path = "__proto__";
  const snapshot = stagingSnapshot(codes.map(code => ({ path, code })));
  assert.equal(snapshot.entries.length, 1);
  assert.equal(snapshot.states[path], "partial");
  assert.deepEqual(snapshot.stagedPaths, [path]);
}

const selection = stagingSnapshot([
  { path: "new.bin", code: "A " },
  { path: "work.ipynb", code: "MM" },
  { path: "removed.ipynb", code: "D " },
  { path: "partial.bin", code: "AM" },
]);
assert.equal(selection.stagedPaths.length, 4);
assert.deepEqual(selection.wholeFiles, ["new.bin"]);
assert.equal(selection.partialNotebook, true);
