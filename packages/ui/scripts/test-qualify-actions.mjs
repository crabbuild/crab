import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import test from "node:test";
import { strToU8, zipSync } from "fflate";
import { verifyJobs, verifyProof } from "./qualify-actions.mjs";

const commit = "a".repeat(40);
function proof(extra = {}, attempt = 2) {
  const bytes = zipSync({
    "commit.txt": strToU8(commit + "\n"),
    "event.txt": strToU8("workflow_dispatch\n"),
    "attempt.txt": strToU8(attempt + "\n"),
    ...extra,
  });
  return [
    {
      name: "run-proof",
      sealed: true,
      bytes: bytes.length,
      sha256: createHash("sha256").update(bytes).digest("hex"),
    },
    bytes,
    commit,
    "workflow_dispatch",
    2,
  ];
}

test("rerun proof must match the expected attempt", () => {
  verifyProof(...proof());
  assert.throws(() => verifyProof(...proof({}, 1)), /attempt.txt/);
});
test("artifact metadata cannot authenticate changed bytes", () => {
  const args = proof();
  args[1][0] ^= 1;
  assert.throws(() => verifyProof(...args), /digest/);
});
test("unexpected ZIP entries fail even with a matching digest", () => {
  assert.throws(
    () => verifyProof(...proof({ extra: strToU8("test") })),
    /ZIP entry/,
  );
});
const success = {
  execution_enabled: true,
  run: { enrollment: "a".repeat(64) },
  status: "success",
  executor_jobs: [],
  jobs: ["build[0]", "verify[0]"].map((id) => ({ id, state: "success" })),
};
test("success still requires both jobs", () => {
  verifyJobs(success);
  assert.throws(
    () => verifyJobs({ ...success, jobs: success.jobs.slice(1) }),
    /two successful/,
  );
});
test("outstanding executor claims block restart", () => {
  assert.throws(
    () => verifyJobs({ ...success, executor_jobs: ["build[0]"] }),
    /remaining claims/,
  );
});
