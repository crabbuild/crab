import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, beforeEach, expect, it } from "vitest";
import { AgentOutput } from "../services/terminal-agent-output";
import { forgetResult, readResult, saveResult } from "../services/terminal-checkpoints";

let root: string;
beforeEach(() => { root = mkdtempSync(path.join(tmpdir(), "agent-result-")); });
afterEach(() => rmSync(root, { recursive: true, force: true }));

it("captures an exit offline, including staged, unstaged and untracked paths with spaces", async () => {
  const git = (...args: string[]) => execFileSync("git", args, { cwd: root, encoding: "utf8" }).trim();
  git("init", "-q", "--initial-branch=topic");
  git("-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false",
    "commit", "-qm", "base", "--allow-empty");
  const head = git("rev-parse", "HEAD");
  const stream = new AgentOutput("claude", root);
  writeFileSync(path.join(root, "partial file"), "staged");
  git("add", "partial file");
  writeFileSync(path.join(root, "partial file"), "unstaged");
  writeFileSync(path.join(root, "new file"), "new");
  stream.finish(0);
  const result = await stream.read();
  expect(result.snapshot).toMatchObject({ branch: "topic", head, truncated: false, files: [
    { code: "AM", path: "partial file", fingerprint: expect.stringMatching(/^[a-f0-9]{64}$/) },
    { code: "??", path: "new file", fingerprint: expect.stringMatching(/^[a-f0-9]{64}$/) },
  ] });
});

it("recovers the provider session after interruption without persisting transcript or answer", () => {
  const session = crypto.randomUUID();
  const stream = new AgentOutput("claude", root, result => saveResult(root, "owner", result, false));
  stream.feed("private output\n" + JSON.stringify({ type: "system", subtype: "init", session_id: session }) + "\n");
  expect(readResult(root, "owner")).toEqual({ session, output: "", recovered: true });
  saveResult(root, "owner", { session, exitCode: 0, report: "private answer", output: "private output" }, false);
  const dir = path.join(root, "agent-results");
  expect(JSON.parse(readFileSync(path.join(dir, readdirSync(dir)[0]), "utf8"))).toEqual({ session, exitCode: 0 });
});

it("recovers OpenCode checkpoints without interpreting a session as a path", () => {
  const session = "ses_0123456789abcdef";
  saveResult(root, "owner", { session, output: "" }, false);
  expect(readResult(root, "owner")?.session).toBe(session);
  saveResult(root, "owner", { session: "ses_../another", output: "" }, false);
  expect(() => readResult(root, "owner")).toThrow("Invalid agent checkpoint");
});

it("retains a messaging failure independently of the saved answer", () => {
  saveResult(root, "owner", { exitCode: 0, messagingFailed: true, messageFailure: "ack", report: "fallback", output: "" }, true);
  expect(readResult(root, "owner")).toMatchObject({ exitCode: 0, messagingFailed: true, messageFailure: "ack", report: "fallback" });
});

it("evicts old checkpoints, scopes retained reports to their owner and clears them on acknowledgement", () => {
  for (let i = 0; i < 33; ++i) saveResult(root, "owner" + i, { exitCode: 0, output: "", report: "done" }, true);
  expect(readdirSync(path.join(root, "agent-results"))).toHaveLength(32);
  expect(readResult(root, "another")).toBeNull();
  expect(readResult(root, "owner32")?.report).toBe("done");
  forgetResult(root, "owner32");
  expect(readResult(root, "owner32")).toBeNull();
});
