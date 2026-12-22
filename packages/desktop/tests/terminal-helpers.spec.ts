import { afterEach, expect, it, vi } from "vitest";
import { requestConfirmation } from "../src/lib/application-dialogs";
import { fingerprint, parseFindings, readRuns, reviewEvidence } from "../src/lib/terminal-runs";
import { TerminalHelpers } from "../src/lib/terminal-helpers";

vi.mock("../src/lib/application-dialogs", () => ({ requestConfirmation: vi.fn(), requestPrompt: vi.fn() }));

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.resetAllMocks();
});

function setup() {
  const crab = {
    termAgentSteer: vi.fn(async () => ({ accepted: true })),
    termAttachments: vi.fn(async () => "/profile/context.json"),
    termReview: vi.fn(async () => ({ snapshot: { head: "0".repeat(40), branch: "main",
      files: [{ path: "user.txt", code: " M" }], truncated: false } })),
    termAgentList: async () => [{ binary: "claude", available: true }],
    getCapabilities: async () => ({ canWorktree: true }),
    rpc: vi.fn(async (): Promise<unknown> => ({ path: "/isolated", created: true, worktree: { head: "0".repeat(40) } })),
    termSpawn: vi.fn(async () => ({ id: "child" })),
    termKill: vi.fn(),
  };
  vi.stubGlobal("window", { crab });
  vi.mocked(requestConfirmation).mockResolvedValue(true);
  const owner = { repoId: "repo", root: "/repo", ownerPath: "/repo", foreground: () => true, append: vi.fn() };
  const changed = vi.fn();
  const helpers = new TerminalHelpers(changed);
  const command = (id: string, ...args: string[]) => helpers.handle(id, args, { ...owner, controller: new AbortController() });
  const launch = (...options: string[]) => command("one", "run", "--bg", "--name", "worker", ...options, "claude", "inspect");
  return { crab, helpers, command, launch, owner, changed };
}

it.each([
  ["codex", "codex", "resume"], ["claude", "claude-code", "--resume"], ["pi", "pi", "--session"],
  ["opencode", "opencode", "--session"], ["antigravity", "antigravity", "--conversation"],
] as const)("opens the exact %s conversation once, without replaying its prompt", async (agent, type, flag) => {
  const { crab, helpers, launch, command } = setup();
  await launch("--worktree", "work");
  const session = agent === "opencode" ? "ses_0123456789abcdef" : crypto.randomUUID();
  helpers.exit("child", 0, { session, output: "" });
  const run = { ...helpers.runs()[0], agent, model: "model-a", effort: agent === "codex" || agent === "opencode" ? "high" : undefined };
  const termAgentCommand = vi.fn().mockResolvedValue({ command: "interactive" });
  Object.assign(crab, { termAgentCommand });
  crab.rpc.mockResolvedValue({ worktrees: [{ path: run.cwd, branch: "work", head: "a".repeat(40) }] });
  const spawn = vi.fn().mockResolvedValue("native");
  const open = () => helpers.openInteractive(run, "repo", "/repo", undefined, spawn);
  await expect(open()).resolves.toBe("native");
  await expect(open()).resolves.toBe("native");
  expect(spawn).toHaveBeenCalledTimes(1);
  expect(spawn).toHaveBeenCalledWith(expect.objectContaining({ cwd: "/isolated", startupCommand: "interactive", agentType: type }));
  const effort = agent === "codex" ? ["-c", "model_reasoning_effort=high"] : [];
  expect(termAgentCommand).toHaveBeenCalledWith(type, ["--model", "model-a", ...effort, flag, session]);
  await expect(command("one", "resume", "worker", "again")).rejects.toThrow("in use");
  helpers.close("native");
  crab.rpc.mockResolvedValue({ worktrees: [{ path: run.cwd, branch: "other", head: "a".repeat(40) }] });
  await expect(open()).rejects.toThrow("unavailable");
  expect(spawn).toHaveBeenCalledTimes(1);
});

it("starts fresh without a session or when changing providers", async () => {
  const { crab, helpers, launch } = setup();
  await launch("--shared");
  helpers.exit("child", 0, { output: "" });
  const termAgentCommand = vi.fn().mockResolvedValue({ command: "interactive" });
  Object.assign(crab, { termAgentCommand });
  const run = helpers.runs()[0];
  const spawn = vi.fn().mockResolvedValue("new");
  await helpers.openInteractive(run, "repo", "/repo", undefined, spawn);
  expect(termAgentCommand).toHaveBeenCalledWith("claude-code", []);
  helpers.finishPreset("new", 0);
  await helpers.openInteractive({ ...run, model: "private", session: crypto.randomUUID() }, "repo", "/repo",
    { type: "pi", name: "Pi", binary: "pi", available: true }, spawn);
  expect(termAgentCommand).toHaveBeenLastCalledWith("pi", []);
});

it("declining a launch creates neither a worktree nor a process", async () => {
  const { launch, crab } = setup();
  vi.mocked(requestConfirmation).mockResolvedValue(false);
  await expect(launch()).rejects.toThrow("declined");
  expect([crab.rpc, crab.termSpawn].map(fn => fn.mock.calls.length)).toEqual([0, 0]);
});

it("keeps direct launches in the composer and verifies the original checkout before resuming", async () => {
  const { helpers, owner, crab, launch } = setup();
  const composer = { directLaunch: () => true, setDirectLaunch: vi.fn() };
  const request = { ...owner, controller: new AbortController(), composer };
  const scan = vi.spyOn(crab, "termAgentList");
  await helpers.handle("one", ["run", "--bg", "--name", "task", "claude", "inspect"], request);
  helpers.exit("child", 0, { session: crypto.randomUUID(), output: "" });
  crab.rpc.mockResolvedValue({ worktrees: [] });
  await expect(helpers.handle("one", ["resume", helpers.runs()[0].runId, "again"], request))
    .rejects.toThrow("original worktree");
  expect(scan).not.toHaveBeenCalled();
  expect(crab.termSpawn).toHaveBeenCalledTimes(1);
  expect(requestConfirmation).not.toHaveBeenCalled();
  vi.mocked(requestConfirmation).mockResolvedValue(false);
  await expect(launch()).rejects.toThrow("declined");
});

it("cancelling during checkout reports the retained worktree without sharing files or spawning", async () => {
  const { helpers, owner, crab } = setup();
  const controller = new AbortController();
  const composer = { directLaunch: () => true, setDirectLaunch: vi.fn() };
  crab.rpc.mockImplementationOnce(async () => {
    controller.abort();
    return { created: true, path: "/isolated", worktree: { head: "a".repeat(40) } };
  });
  const request = { ...owner, controller, composer, progress: vi.fn(), attachments: "[]" };
  await expect(helpers.handle("one", ["run", "--bg", "--name", "task", "claude", "inspect"], request))
    .rejects.toThrow("Worktree retained at /isolated");
  expect(request.progress.mock.calls).toEqual([["worktree"]]);
  expect(crab.termAttachments).not.toHaveBeenCalled();
  expect(crab.termSpawn).not.toHaveBeenCalled();
});

it("shows snapshots before launch and keeps declined context out of storage", async () => {
  const { helpers, owner, crab } = setup();
  vi.mocked(requestConfirmation).mockResolvedValue(false);
  const attachments = JSON.stringify([{ label: "local", text: "private material" }]);
  await expect(helpers.handle("one", ["run", "--bg", "--name", "worker", "claude", "inspect"],
    { ...owner, controller: new AbortController(), attachments })).rejects.toThrow("declined");
  expect(vi.mocked(requestConfirmation).mock.calls[0][0]).toMatchObject({ attachments: JSON.parse(attachments) });
  expect(crab.termAttachments).not.toHaveBeenCalled();
});

it("waits for Pi acceptance and shares approved context separately when steering", async () => {
  const { helpers, owner, crab, command } = setup();
  crab.termAgentList = async () => [{ binary: "pi", available: true }];
  await command("one", "run", "--bg", "--name", "worker", "pi", "inspect");
  vi.mocked(requestConfirmation).mockClear();
  const attachments = JSON.stringify([{ label: "notes", text: "private material" }]);
  const steer = helpers.handle("one", ["steer", "worker", "check"], { ...owner, controller: new AbortController(), attachments });
  await expect(steer).resolves.toEqual({ accepted: true });
  expect(requestConfirmation).toHaveBeenCalledTimes(1);
  expect(vi.mocked(requestConfirmation).mock.calls[0][0]).toContain("private material");
  expect(crab.termAgentSteer).toHaveBeenCalledWith("child", "/repo", expect.stringContaining("/profile/context.json"));
  expect(JSON.stringify(crab.termAgentSteer.mock.calls)).not.toContain("private material");
});

it("cancels pending approval when a parent disappears", async () => {
  const { launch, helpers, crab } = setup();
  vi.mocked(requestConfirmation).mockImplementation(async () => { helpers.close("one"); return true; });
  await expect(launch()).rejects.toThrow("no longer active");
  expect(crab.rpc).not.toHaveBeenCalled();
});

it("preserves an isolated checkout if the CLI fails to start", async () => {
  const { launch, crab } = setup();
  crab.termSpawn.mockRejectedValue(new Error("missing CLI"));
  await expect(launch("--worktree", "codex/test")).rejects.toThrow("Worktree retained at /isolated");
  expect(crab.rpc.mock.calls).toEqual([["git_worktree_add", expect.objectContaining({
    branch: "codex/test", start_point: "HEAD", create_branch: true, hydration: "pointers_only",
  })]]);
});

it("shares the owning checkout only on explicit request", async () => {
  const { launch, crab } = setup();
  await launch("--shared");
  expect(crab.rpc).not.toHaveBeenCalled();
  expect(crab.termSpawn).toHaveBeenCalledWith({
    cwd: "/repo", ownerPath: "/repo", sessionType: "in-process", helper: { agent: "claude", task: "inspect" },
  });
});

it("captures shared edits before the process can write, keeping the baseline out of history", async () => {
  const { launch, crab, owner, helpers } = setup();
  await launch("--shared");
  expect(crab.termReview).toHaveBeenCalledBefore(crab.termSpawn);
  expect(owner.append).toHaveBeenCalledWith(expect.objectContaining({
    baseline: expect.objectContaining({ files: [{ path: "user.txt", code: " M" }] }),
  }));
  expect(helpers.runs()[0]).not.toHaveProperty("baseline");
});

it("restricts discovery, delivery and cancellation to direct family", async () => {
  const { launch, command, crab } = setup();
  await launch();
  await expect(command("two", "list")).resolves.toEqual([]);
  await expect(command("two", "send", "worker", "hello")).rejects.toThrow();
  await expect(command("two", "stop", "worker")).rejects.toThrow();
  await expect(command("child", "run")).rejects.toThrow();
  await expect(launch()).rejects.toThrow("already in use");
  expect(crab.termKill).not.toHaveBeenCalled();
});

it("delivers each report once, followed by the actual process exit", async () => {
  const { launch, command, helpers } = setup();
  await launch();
  const waiting = command("one", "wait", "worker");
  await command("child", "send", "parent", "reviewed");
  helpers.exit("child", 7);
  await expect(waiting).resolves.toEqual({ from: "worker", text: "reviewed" });
  await expect(command("one", "wait", "worker")).resolves.toMatchObject({ exitCode: 7 });
  await expect(command("one", "receive")).resolves.toEqual([]);
});

it("bounds inboxes and lets the recipient drain them", async () => {
  const { launch, command } = setup();
  await launch();
  for (let i = 0; i < 32; i++) await command("one", "send", "worker", "data");
  await expect(command("one", "send", "worker", "overflow")).rejects.toThrow("full");
  await expect(command("child", "receive")).resolves.toHaveLength(32);
  await expect(command("child", "receive")).resolves.toEqual([]);
});

it("ends a pending wait and terminates the running helper with its parent", async () => {
  const { launch, command, helpers, crab } = setup();
  await launch();
  const waiting = command("one", "wait", "worker");
  helpers.close("one");
  await expect(waiting).rejects.toThrow("closed");
  expect(crab.termKill).toHaveBeenCalledWith("child");
});

it("times out without stopping the helper and supports an explicit stop", async () => {
  vi.useFakeTimers();
  const { launch, command, crab } = setup();
  await launch();
  const waiting = command("one", "wait", "worker");
  await vi.advanceTimersByTimeAsync(30000);
  await expect(waiting).resolves.toEqual({ timeout: true });
  expect(crab.termKill).not.toHaveBeenCalled();
  await command("one", "stop", "worker");
  expect(crab.termKill).toHaveBeenCalledWith("child");
});

it("interrupting wait leaves later reports for the parent", async () => {
  const { launch, helpers, command, owner } = setup();
  await launch();
  const controller = new AbortController();
  const waiting = helpers.handle("one", ["wait", "worker"], { ...owner, controller });
  controller.abort();
  await expect(waiting).rejects.toMatchObject({ name: "AbortError" });
  await command("child", "send", "parent", "finished");
  await expect(command("one", "receive")).resolves.toEqual([{ from: "worker", text: "finished" }]);
});

it("waiting for one helper preserves a second helper's reports", async () => {
  const { launch, crab, command } = setup();
  await launch();
  crab.termSpawn.mockResolvedValueOnce({ id: "other" });
  await command("one", "run", "--bg", "--name", "check", "claude", "test");
  const waiting = command("one", "wait", "worker");
  await command("other", "send", "parent", "tested");
  await command("child", "send", "parent", "changed");
  await expect(waiting).resolves.toEqual({ from: "worker", text: "changed" });
  await expect(command("one", "receive")).resolves.toEqual([{ from: "check", text: "tested" }]);
});

it.each(["../outside", "--detach", "bad..branch"])("refuses invalid branch %s before confirmation", async branch => {
  await expect(setup().launch("--worktree", branch)).rejects.toThrow("Invalid worktree branch");
  expect(requestConfirmation).not.toHaveBeenCalled();
});

it("distinguishes an exit without a report from successful message delivery", async () => {
  const { launch, command, helpers } = setup();
  await launch();
  helpers.exit("child", 0);
  await expect(command("one", "wait", "worker")).resolves.toMatchObject({ exitCode: 0, reported: false });
});

it("includes a per-task model choice in the confirmation and CLI launch", async () => {
  const { launch, crab } = setup();
  await launch("--model", "test-model");
  expect(requestConfirmation).toHaveBeenCalledWith(expect.objectContaining({
    name: "worker", provider: "Claude Code (test-model)", task: "inspect",
  }), expect.any(AbortSignal), undefined);
  expect(crab.termSpawn).toHaveBeenCalledWith(expect.objectContaining({
    helper: { agent: "claude", task: "inspect", model: "test-model" },
  }));
});

it("rejects an option in place of a model name before launch", async () => {
  const { launch } = setup();
  await expect(launch("--model", "--other-flag")).rejects.toThrow("Invalid model");
  expect(requestConfirmation).not.toHaveBeenCalled();
});

it("shows quiet without declaring completion and respects explicit input requests", async () => {
  vi.useFakeTimers();
  const { launch, helpers, command, changed } = setup();
  await launch();
  vi.advanceTimersByTime(30_000);
  helpers.checkActivity();
  await expect(command("one", "status", "worker")).resolves.toMatchObject({ state: "running", activity: "quiet" });
  helpers.output("child");
  await command("child", "signal", "blocked");
  helpers.output("child");
  vi.advanceTimersByTime(30_000);
  helpers.checkActivity();
  await command("child", "signal", "clear");
  expect(changed.mock.calls.map(([, state]) => state)).toEqual(["working", "quiet", "working", "blocked", "quiet"]);
});

it("stops tracking a preset when the interactive command finishes", () => {
  const { helpers, changed } = setup();
  helpers.track("preset");
  helpers.finishPreset("preset", 1);
  helpers.output("preset");
  helpers.checkActivity();
  expect(changed.mock.calls).toEqual([["preset", "working", undefined], ["preset", "error", "Exit 1"]]);
});

it("keeps live worktree review and unread counts scoped to the parent", async () => {
  const { launch, command } = setup();
  await launch();
  await command("child", "send", "parent", "ready");
  await expect(command("two", "changes", "worker")).rejects.toThrow();
  await expect(command("two", "status", "worker")).rejects.toThrow();
  await expect(command("one", "history")).resolves.toEqual([]);
  await expect(command("one", "status", "worker")).resolves.toMatchObject({ unread: 1 });
  await command("one", "receive");
  await expect(command("one", "status", "worker")).resolves.toMatchObject({ unread: 0 });
});

it("retains only verified checkout metadata and requires a new task after interruption", async () => {
  const { launch, command, helpers, crab } = setup();
  await launch("--model", "model-1", "--effort", "high");
  const [run] = helpers.history;
  helpers.close("child");
  helpers.history = readRuns([
    { ...run, branch: undefined }, { ...run, base: "HEAD" }, { ...run, model: "--bad" }, { ...run, effort: "unsupported" },
    { ...run, task: "discard this", inbox: ["private"] }, run,
  ]);
  await expect(command("one", "history")).resolves.toEqual([{ ...run, state: "interrupted" }]);
  await expect(command("one", "attention", "--json")).resolves.toMatchObject([{ runId: run.runId, reason: "interrupted" }]);
  await expect(command("one", "wait", "--attention")).resolves.toMatchObject({
    reason: "attention", jobs: [{ runId: run.runId, state: "interrupted" }],
  });
  crab.rpc.mockResolvedValue({ worktrees: [{ path: run.cwd, branch: run.branch, head: "a".repeat(40) }] });
  await Promise.all([
    command("one", "continue", run.runId, "new task"),
    expect(command("two", "continue", run.runId, "other task")).rejects.toThrow(),
  ]);
  expect(crab.termSpawn).toHaveBeenCalledTimes(2);
  expect(crab.termSpawn).toHaveBeenLastCalledWith(expect.objectContaining({
    cwd: run.cwd, helper: { agent: "claude", model: "model-1", effort: "high", task: "new task" },
  }));
});

it("clears both model overrides when a chat reply selects CLI defaults", async () => {
  const { launch, helpers, crab, owner } = setup();
  await launch("--model", "sonnet", "--effort", "high");
  const [run] = helpers.history;
  helpers.close("child");
  crab.rpc.mockResolvedValue({ worktrees: [{ path: run.cwd, branch: run.branch, head: "a".repeat(40) }] });
  await helpers.handle("one", ["continue", run.runId, "new task"], {
    ...owner, controller: new AbortController(), choice: {},
    composer: { directLaunch: () => true, setDirectLaunch: vi.fn() },
  });
  expect(crab.termSpawn).toHaveBeenLastCalledWith(expect.objectContaining({
    cwd: run.cwd, helper: { agent: "claude", acp: true, conversationId: run.runId, model: undefined, effort: undefined, task: "new task" },
  }));
});

it("refuses review data and continuation after a branch switch", async () => {
  const { launch, command, helpers, crab } = setup();
  await launch();
  const [run] = helpers.history;
  helpers.close("child");
  crab.rpc.mockResolvedValue({ worktrees: [{ path: run.cwd, branch: "other", head: "a".repeat(40) }] });
  await expect(command("one", "changes", run.runId)).rejects.toThrow("unavailable");
  await expect(command("one", "continue", run.runId, "new task")).rejects.toThrow("unavailable");
  expect(crab.termSpawn).toHaveBeenCalledTimes(1);
});

it("closes the temporary repository handle even when collecting changes fails", async () => {
  const { launch, command, crab, helpers } = setup();
  await launch();
  const [run] = helpers.history;
  crab.rpc.mockResolvedValueOnce({ worktrees: [{ path: run.cwd, branch: run.branch, head: "b".repeat(40) }] })
    .mockResolvedValueOnce({ selected_id: null })
    .mockResolvedValueOnce({ repo_id: "temporary" })
    .mockRejectedValueOnce(new Error("status failed"));
  await expect(command("one", "changes", "worker")).rejects.toThrow("status failed");
  expect(crab.rpc).toHaveBeenLastCalledWith("close", { repo_id: "temporary" });
});

it("reports a final answer to every subscriber without draining the parent inbox", async () => {
  const { helpers, launch, command } = setup();
  await launch();
  const { cursor } = await command("one", "events", "--once") as { cursor: string };
  const read = () => command("one", "events", "--after", cursor);
  const pending = [read(), read()];
  helpers.exit("child", 0, { output: "line 1\r\nline 2\r\n", report: "done" });
  for (const response of pending) await expect(response).resolves.toMatchObject({
    reset: false, events: [{ type: "report", text: "done" }, { type: "exit", exitCode: 0 }],
  });
  await expect(command("two", "events", "--once")).resolves.toMatchObject({ events: [] });
  await expect(command("one", "receive")).resolves.toEqual([{ from: "worker", text: "done" }]);
  await expect(command("one", "read", "worker", "--lines", "1")).resolves.toMatchObject({ lines: ["line 2"] });
  await expect(command("one", "read", "worker", "--lines", "501")).rejects.toThrow("500");
});

it("releases a cancelled subscriber and flags a stale cursor", async () => {
  const { helpers, command, owner } = setup();
  const response = await command("one", "events", "--once", "--after", "stale") as { cursor: string; reset: boolean };
  expect(response.reset).toBe(true);
  const controller = new AbortController();
  const pending = helpers.handle("one", ["events", "--after", response.cursor], { ...owner, controller });
  controller.abort();
  await expect(pending).rejects.toThrow();
});

it("does not duplicate an explicit reply with the provider's final answer", async () => {
  const { helpers, launch, command } = setup();
  await launch();
  await command("child", "send", "parent", "answer");
  helpers.exit("child", 0, { output: "", report: "sent" });
  await expect(command("one", "receive")).resolves.toEqual([{ from: "worker", text: "answer" }]);
});

it("detaches durable helpers on shutdown and rejects a durable shared checkout", async () => {
  const { helpers, launch, crab } = setup();
  await expect(launch("--durable", "--shared")).rejects.toThrow("isolated");
  await launch("--durable");
  helpers.close("one", true);
  expect(crab.termKill).not.toHaveBeenCalled();
  expect(crab.termSpawn).toHaveBeenCalledWith(expect.objectContaining({ sessionType: "daemon" }));
});

it("rejects a merge when the helper branch moves after collection", async () => {
  const { helpers, launch, command, crab } = setup();
  await launch("--worktree", "test");
  const tree = { path: "/isolated", branch: "test", head: "a".repeat(40) };
  helpers.exit("child", 0, { output: "", snapshot: { ...tree, files: [], truncated: false } });
  crab.rpc.mockResolvedValueOnce({ worktrees: [{ ...tree, head: "b".repeat(40) }] });
  await expect(command("one", "merge", "worker")).rejects.toThrow("advanced");
  expect(requestConfirmation).toHaveBeenCalledTimes(1);
});

it.each(["destination", "storage warnings", "predicted tree"])("checks %s again after integration approval", async change => {
  const { helpers, launch, command, crab } = setup();
  await launch("--worktree", "test");
  helpers.exit("child", 0, { output: "", snapshot: { head: "a".repeat(40), branch: "test", files: [], truncated: false } });
  const source = { path: "/isolated", branch: "test", head: "a".repeat(40) };
  const parent = { path: "/repo", branch: "main", head: "b".repeat(40) };
  const snapshot = { head: source.head, branch: "test", files: [], truncated: false };
  const warnings: { path: string; message: string; committed: boolean }[] = [];
  let tree = source.head;
  Object.assign(crab, { termIntegration: async () => ({ tree }), termReview: async () => ({ snapshot, warnings }), termChecks: async () => [], termWorktrees: async () => [] });
  crab.rpc.mockImplementation(async () => ({
    worktrees: [source, parent], entries: [], commits: [], files: [], repo_id: "temp",
  }));
  vi.mocked(requestConfirmation).mockImplementation(async () => {
    if (change === "destination") parent.branch = "other";
    else if (change === "predicted tree") tree = "c".repeat(40);
    else warnings.push({ path: "asset", message: "Malformed LFS pointer", committed: false });
    return true;
  });
  await expect(command("one", "merge", "worker")).rejects.toThrow("changed");
  expect(crab.rpc).not.toHaveBeenCalledWith("git_merge", expect.anything());
});

it("blocks integration if the process owner could not capture the final commit", async () => {
  const { helpers, launch, command, crab } = setup();
  await launch("--worktree", "test");
  helpers.exit("child", 0);
  crab.rpc.mockResolvedValueOnce({ worktrees: [{ path: "/isolated", branch: "test", head: "a".repeat(40) }] });
  await expect(command("one", "merge", "worker")).rejects.toThrow("Unverified");
  expect(requestConfirmation).toHaveBeenCalledTimes(1);
});

it("wakes group observers on blocked activity, reports and exit without consuming messages", async () => {
  const { launch, command, helpers } = setup();
  await launch();
  const attention = command("one", "wait", "--attention");
  helpers.signal("child", "blocked");
  await expect(attention).resolves.toMatchObject({ reason: "attention" });
  helpers.signal("child", "working");
  const report = command("one", "wait", "--any");
  const done = command("one", "wait", "--all");
  await command("child", "send", "parent", "ready");
  await expect(report).resolves.toMatchObject({ reason: "report" });
  helpers.exit("child", 0);
  await expect(done).resolves.toMatchObject({ reason: "all" });
  expect(await command("one", "receive")).toEqual([{ from: "worker", text: "ready" }]);
});

it("bounds group waits and wakes when a child closes", async () => {
  vi.useFakeTimers();
  const { launch, command, helpers } = setup();
  await launch();
  await expect(command("one", "wait", "--any", "--timeout", "601")).rejects.toThrow("600");
  const wait = command("one", "wait", "--all", "--timeout", "1");
  await vi.advanceTimersByTimeAsync(1000);
  await expect(wait).resolves.toMatchObject({ reason: "timeout" });
  const closing = command("one", "wait", "--all");
  helpers.close("child");
  await expect(closing).resolves.toMatchObject({ reason: "closed" });
});

it("counts received messages and replies only for the owning parent", async () => {
  const { launch, command } = setup();
  await launch();
  await command("one", "send", "worker", "read this");
  await expect(command("one", "messages", "worker")).resolves.toMatchObject({ queued: 1, received: 0, replied: 0 });
  await command("child", "receive");
  await command("child", "send", "parent", "done");
  await expect(command("one", "messages", "worker")).resolves.toMatchObject({ queued: 0, received: 1, replied: 1 });
  await expect(command("two", "messages", "worker")).rejects.toThrow();
});

it("keeps follow-ups out of the running process, other parents and saved history", async () => {
  const { launch, helpers, command, crab } = setup();
  await launch("--durable");
  const [job] = helpers.history;
  await command("one", "follow-up", "worker", "private task");
  expect(helpers.draft("two", job.runId)).toBeUndefined();
  expect(helpers.draft("one", job.runId)).toBe("private task");
  helpers.exit("child", 0);
  expect(JSON.stringify(helpers.history)).not.toContain("private task");
  expect(crab.termSpawn).toHaveBeenCalledTimes(1);
});

it("warns across parent terminals without exposing another helper's mailbox", async () => {
  const { launch, helpers, command, crab } = setup();
  await launch("--worktree", "first");
  crab.termSpawn.mockResolvedValueOnce({ id: "second" });
  crab.rpc.mockResolvedValueOnce({ path: "/other", created: true, worktree: { head: "0".repeat(40) } });
  await command("two", "run", "--bg", "--name", "other", "--worktree", "second", "claude", "test");
  await command("second", "send", "parent", "private reply");
  const worktrees = helpers.history.map(run => ({ path: run.cwd, branch: run.branch, head: run.base }));
  const snapshot = { head: "0".repeat(40), branch: "first", files: [{ path: "a", code: "??" }], truncated: false };
  Object.assign(crab, { termReview: async () => ({ snapshot }) });
  crab.rpc.mockResolvedValue({ worktrees, entries: snapshot.files, repo_id: "temp", kind: "git" });
  await expect(command("one", "changes", "worker")).resolves.toMatchObject({
    overlaps: [{ name: "other", branch: "second", paths: ["a"] }],
  });
  await expect(command("one", "receive")).resolves.toEqual([]);
  await expect(command("two", "receive")).resolves.toEqual([{ from: "other", text: "private reply" }]);
});

it("preserves unread reports independently of closed tabs and reused names", async () => {
  const { helpers, launch, command } = setup();
  await launch();
  helpers.exit("child", 0, { output: "", report: "original" });
  const [first] = helpers.history;
  helpers.close("child");
  await launch();
  expect(await command("one", "status", "worker")).toMatchObject({ unread: 0 });
  const alerts = await command("one", "attention", "--json");
  expect(alerts).toMatchObject([{ runId: first.runId, reason: "unread", state: "closed" }]);
  expect(await command("one", "wait", "--attention")).toMatchObject({ reason: "report", jobs: alerts });
  expect(await command("two", "attention", "--json")).toEqual([]);
  expect(await command("one", "receive")).toEqual([{ from: "worker", text: "original", runId: first.runId }]);
  expect(helpers.reports("one")).toEqual([]);
});

it("routes recovered reports by run ID even when two parents used the same name", async () => {
  const { helpers, command, crab } = setup();
  const termAgentAck = vi.fn(async () => {});
  Object.assign(crab, { termAgentAck });
  for (const label of ["lint", "types"]) {
    const result = { exitCode: 0, output: "", report: label };
    helpers.restore({ runId: "@" + label, durableId: label, parentId: "old-" + label, name: "review", cwd: "/" + label,
      branch: label, agent: "codex", startedAt: 1, reported: false }, "one", result, "/repo");
    helpers.exit(label, 0, result);
  }
  await expect(command("one", "wait", "review")).rejects.toThrow("run ID");
  expect(await command("one", "wait", "@types")).toMatchObject({ text: "types" });
  expect(termAgentAck.mock.calls).toEqual([["types", "/repo"]]);
  expect(helpers.runs()).toMatchObject([
    { tabId: "types", ownerTabId: "one", unread: 0 },
    { tabId: "lint", ownerTabId: "one", unread: 1 },
  ]);
  expect(await command("one", "status", "@types")).not.toHaveProperty("ownerTabId");
  expect(await command("one", "status", "@lint")).toMatchObject({ unread: 1 });
  helpers.close("lint");
  expect(termAgentAck).toHaveBeenCalledTimes(1);
  expect(await command("one", "wait", "@lint")).toMatchObject({ text: "lint", runId: "@lint" });
  expect(termAgentAck).toHaveBeenCalledTimes(2);
});

it("wakes an attention wait on a missing report while other tasks run", async () => {
  const { helpers, launch, command, crab } = setup();
  await launch();
  crab.termSpawn.mockResolvedValueOnce({ id: "second" });
  await command("one", "run", "--bg", "--name", "second", "claude", "inspect");
  const waiting = command("one", "wait", "--attention", "--timeout", "1");
  helpers.exit("child", 0);
  await expect(waiting).resolves.toMatchObject({ reason: "attention" });
});

it("requires explicit consent before keeping a draft and excludes its contents from discovery", async () => {
  const { helpers, launch, command } = setup();
  await launch("--durable");
  vi.mocked(requestConfirmation).mockResolvedValueOnce(false);
  await expect(command("one", "follow-up", "worker", "sensitive", "--keep")).rejects.toThrow("not saved");
  expect(helpers.history[0].savedDraft).toBeUndefined();
  await command("one", "follow-up", "worker", "sensitive", "--keep");
  expect(helpers.history[0].savedDraft).toBe("sensitive");
  expect(JSON.stringify(await command("one", "list"))).not.toContain("sensitive");
  expect(helpers.draft("two", helpers.history[0].runId)).toBeUndefined();
  await command("one", "follow-up", "worker", "--clear");
  expect(helpers.history[0].savedDraft).toBeUndefined();
});

it.each(["unread", "tool failure"])("flags %s despite a successful final answer", async reason => {
  const { helpers, launch, command } = setup();
  await launch();
  if (reason === "unread") await command("one", "send", "worker", "check this");
  const outcome = helpers.exit("child", 0, { output: "", report: "fallback", messagingFailed: reason === "tool failure" });
  expect(outcome).toBe("messagingFailed");
  await expect(command("one", "wait", "--attention")).resolves.toMatchObject({
    reason: "attention", jobs: [{ messagingFailed: true, reported: true, exitCode: 0 }],
  });
  await expect(command("one", "messages", "worker")).resolves.toMatchObject({ messagingFailed: true, received: 0 });
  await expect(command("one", "receive")).resolves.toEqual([{ from: "worker", text: "fallback" }]);
  expect(readRuns(helpers.runs())[0]).toMatchObject({ messagingFailed: true });
});

it("keeps a rejected reply visible when the agent sends a later report", async () => {
  const { helpers, launch, command } = setup();
  await launch();
  await expect(command("child", "send", "parent", "")).rejects.toThrow("message");
  await command("child", "send", "parent", "fallback");
  expect(helpers.exit("child", 0)).toBe("messagingFailed");
  await expect(command("one", "receive")).resolves.toEqual([{ from: "worker", text: "fallback" }]);
});

it("restricts task navigation to the selected owner and hides private siblings", async () => {
  const { helpers, launch, owner, command } = setup();
  const run = await launch() as { runId: string };
  const navigate = vi.fn();
  const navigateAs = (id: string, active: boolean, ...args: string[]) =>
    helpers.handle(id, args, { ...owner, foreground: () => active, navigate, controller: new AbortController() });
  await expect(command("two", "tree")).resolves.toMatchObject({ children: [] });
  await expect(navigateAs("one", false, "focus", "worker")).rejects.toThrow("parent");
  await expect(navigateAs("two", true, "peek", run.runId)).rejects.toThrow("matching");
  await expect(navigateAs("child", true, "worktree", "open", run.runId)).rejects.toThrow("parent");
  expect(navigate).not.toHaveBeenCalled();
  await navigateAs("one", true, "focus", "parent");
  await navigateAs("one", true, "peek", "worker");
  await navigateAs("one", true, "worktree", "open", run.runId);
  expect(navigate.mock.calls).toEqual([["focus", "one"], ["peek", "child"], ["worktree", "child"]]);
});

it("marks a completion seen without acknowledging its report", async () => {
  const { helpers, launch, command } = setup();
  await launch();
  helpers.signal("child", "blocked", "Choose a branch");
  await expect(command("one", "attention", "--json")).resolves.toMatchObject([{ activity: "blocked" }]);
  await expect(command("one", "events", "--once")).resolves.toMatchObject({
    events: expect.arrayContaining([expect.objectContaining({ type: "assistance", text: "Choose a branch" })]),
  });
  helpers.exit("child", 0, { output: "", report: "complete" });
  helpers.markSeen("child");
  expect(helpers.runs()[0]).toMatchObject({ seen: true, unread: 1 });
  await command("one", "receive");
  await expect(command("one", "attention", "--json")).resolves.toEqual([]);
});

it("tracks each retrieval without retaining message bodies in history or receipts", async () => {
  const { helpers, launch, command } = setup();
  await launch();
  await command("one", "send", "worker", "private");
  await command("one", "send", "worker", "private");
  const before = await command("one", "messages", "worker") as { deliveries: { id: string }[] };
  expect(new Set(before.deliveries.map(item => item.id)).size).toBe(2);
  expect(JSON.stringify([before, helpers.history])).not.toContain("private");
  await command("child", "receive");
  await expect(command("one", "messages", "worker")).resolves.toMatchObject({
    deliveries: before.deliveries.map(({ id }) => ({ id, receivedAt: expect.any(Number) })),
  });
});

it("shows an undelivered message only to its parent and never saves its text", async () => {
  const { helpers, command, launch } = setup();
  await launch();
  await command("one", "send", "worker", "private note");
  expect(await helpers.delivery("child", "two")).toBeUndefined();
  expect(await helpers.delivery("child", "one")).toMatchObject({ deliveries: [{ state: "Queued", text: "private note" }] });
  helpers.exit("child", 0);
  expect(await helpers.delivery("child", "one")).toMatchObject({ deliveries: [{ state: "Undelivered" }] });
  await expect(command("one", "messages", "worker")).resolves.toMatchObject({
    messageFailure: "interrupted", deliveries: [{ state: "interrupted" }],
  });
  expect(JSON.stringify(helpers.history)).not.toContain("private note");
});

it("accepts only explicit scoped findings without trusting a reviewer disposition", () => {
  const issue = { path: "src/main.ts", severity: "issue", line: 4, message: "Missing error check", state: "dismissed" };
  const reply = JSON.stringify({ findings: [issue, { ...issue, path: "../secret" }, { ...issue, path: "other" },
    { ...issue, line: 0 }, { ...issue, severity: "approve" }, { ...issue, message: "\u202e" }] });
  expect(parseFindings(reply, issue.path)).toEqual([{ ...issue, state: "open" }]);
  expect(parseFindings("Approved! " + reply)).toEqual([]);
});

it("restores review scope and invalidates stale commits and same-path patch rewrites", async () => {
  const { helpers, launch, crab } = setup();
  await launch("--worktree", "source");
  const head = "a".repeat(40);
  const source = { ...helpers.history[0], tip: head };
  const link = { runId: source.runId, base: source.base!, head };
  const reviewer = { ...source, name: "review", reported: true, exitCode: 0, base: head,
    branch: "other", runId: "@" + crypto.randomUUID(), reviewOf: link };
  const runs = readRuns([source, reviewer]);
  expect(await reviewEvidence("repo", source, head, runs)).toMatchObject({
    reviewerId: reviewer.runId, scope: "Commits", status: "Reported",
  });
  const interrupted = { ...reviewer, exitCode: undefined, state: "interrupted" };
  expect(await reviewEvidence("repo", source, head, [interrupted])).toMatchObject({ status: "Incomplete" });
  const additional = { ...reviewer, agent: "pi" as const, runId: "@" + crypto.randomUUID(), startedAt: reviewer.startedAt + 1 };
  expect((await reviewEvidence("repo", source, head, [...runs, additional]))?.reports.map(item => item.reviewerId))
    .toEqual([additional.runId, reviewer.runId]);
  const newer = "b".repeat(40);
  expect(await reviewEvidence("repo", { ...source, tip: newer }, newer, runs)).toMatchObject({ status: "Outdated" });
  const reviewOf = { ...link, file: "notes.txt", patch: await fingerprint("first") };
  const restored = readRuns([{ ...reviewer, reviewOf }]);
  const termPatch = vi.fn(async () => "first");
  Object.assign(crab, { termPatch });
  expect(await reviewEvidence("repo", source, head, restored)).toMatchObject({ scope: "Working patch", status: "Reported" });
  termPatch.mockResolvedValue("second");
  expect(await reviewEvidence("repo", source, head, restored)).toMatchObject({ status: "Outdated" });
  expect(JSON.stringify(restored)).not.toContain("first");
});

it("keeps meaningful events through quiet ticks and snapshots the live inbox on reset", async () => {
  vi.useFakeTimers();
  const { helpers, command, launch } = setup();
  await launch();
  const { cursor } = await command("one", "events", "--once") as { cursor: string };
  await command("child", "send", "parent", "inspect this");
  for (let i = 0; i < 90; i++) {
    vi.advanceTimersByTime(3000);
    helpers.checkActivity();
  }
  expect(await command("one", "events", "--once", "--after", cursor)).toMatchObject({
    reset: false, events: [{ type: "report" }, { type: "activity", activity: "quiet" }],
  });
  expect(await command("one", "events", "--once", "--after", "expired")).toMatchObject({
    reset: true, snapshot: { reports: [{ text: "inspect this" }], children: [{ activity: "quiet", unread: 1 }] },
  });
  expect(await command("one", "receive")).toEqual([{ from: "worker", text: "inspect this" }]);
});

it("keeps questions separate from reports, rejects stale replies and requires explicit acknowledgement", async () => {
  const { launch, command } = setup();
  await launch();
  const { id } = await command("child", "ask", "parent", "Which path?") as { id: string };
  await command("child", "signal", "clear");
  expect(await command("one", "wait", "worker")).toMatchObject({ activity: "blocked", reported: false, question: { id } });
  await expect(command("two", "reply", "worker", id, "a")).rejects.toThrow();
  await expect(command("one", "reply", "worker", "old", "a")).rejects.toThrow();
  await command("one", "reply", "worker", id, "a");
  await expect(command("one", "reply", "worker", id, "b")).rejects.toThrow();
  await expect(command("child", "ack", id)).rejects.toThrow();
  expect(await command("child", "receive")).toEqual([{ from: "parent", text: "a", questionId: id }]);
  await command("child", "ack", id);
  expect(await command("one", "messages", "worker")).toMatchObject({ question: { id, acknowledgedAt: expect.any(Number) } });
  expect(await command("one", "receive")).toEqual([]);
});

it("keeps a durable task and its mailbox under the new owner without relaunching", async () => {
  const { helpers, launch, command, crab } = setup();
  await launch("--durable");
  helpers.reparent("one", "new");
  helpers.close("one");
  expect(crab.termKill).not.toHaveBeenCalled();
  expect(crab.termSpawn).toHaveBeenCalledTimes(1);
  expect(await command("one", "list")).toEqual([]);
  expect(await command("new", "list")).toMatchObject([{ name: "worker", rebound: true, parentId: "new" }]);
  expect(helpers.history[0]).toMatchObject({ parentId: "new", originalParentId: "one" });
});

it("restricts specialists to one approved level and keeps sibling tasks private", async () => {
  const { launch, command, crab, helpers } = setup();
  await launch("--worktree", "topic");
  const head = "0".repeat(40);
  const trees = { worktrees: [{ path: "/isolated", branch: "topic", head }] };
  crab.rpc.mockResolvedValueOnce(trees).mockResolvedValueOnce(trees);
  crab.termSpawn.mockResolvedValueOnce({ id: "specialist" });
  await command("child", "delegate", "checks", "claude", "inspect");
  expect(await command("child", "list")).toMatchObject([{ name: "checks" }]);
  await expect(command("specialist", "delegate", "more", "claude", "inspect")).rejects.toThrow("one level");
  await expect(command("specialist", "read", "worker")).rejects.toThrow();
  await expect(command("child", "stop", "checks")).rejects.toThrow();
  expect(crab.termKill).not.toHaveBeenCalled();
  helpers.exit("specialist", 0, { report: "checked", output: "" });
  expect(await command("child", "wait", "checks")).toMatchObject({ report: "checked" });
  expect(await command("one", "receive")).toEqual([{ from: "checks", text: "checked" }]);
});

it("cancels a delegation if its requester exits during confirmation", async () => {
  const { launch, command, crab, helpers } = setup();
  await launch("--worktree", "topic");
  crab.rpc.mockResolvedValueOnce({ worktrees: [{ path: "/isolated", branch: "topic", head: "0".repeat(40) }] });
  vi.mocked(requestConfirmation).mockImplementationOnce(async () => {
    helpers.exit("child", 0);
    return true;
  });
  await expect(command("child", "delegate", "checks", "claude", "inspect")).rejects.toThrow("no longer active");
  expect(crab.termSpawn).toHaveBeenCalledTimes(1);
});

it("resumes opaque ACP IDs only inside the original chat", async () => {
  const { helpers, owner, crab, command } = setup();
  const request = { ...owner, controller: new AbortController(), composer: { directLaunch: () => true, setDirectLaunch: vi.fn() } };
  await helpers.handle("one", ["run", "--bg", "--name", "worker", "claude", "hello"], request);
  helpers.exit("child", 0, { output: "", acp: { messages: [], session: "opaque/session" } });
  const [run] = helpers.runs();
  expect(run.canResumeChat).toBe(true);
  expect(run.session).toBeUndefined();
  expect(JSON.stringify(helpers.history)).not.toContain("opaque/session");
  await expect(command("one", "resume", run.runId, "again")).rejects.toThrow("No CLI session");
  crab.rpc.mockResolvedValue({ worktrees: [{ path: run.cwd, branch: run.branch, head: "a".repeat(40) }] });
  await helpers.handle("one", ["resume", run.runId, "again"], request);
  expect(crab.termSpawn).toHaveBeenLastCalledWith(expect.objectContaining({
    helper: expect.objectContaining({ acp: true, session: "opaque/session" }),
  }));
});

it("keeps composer turns local to their tab and out of CLI and saved run data", async () => {
  const { helpers, owner, command } = setup();
  await helpers.handle("one", ["run", "--bg", "--name", "worker", "claude", "private question"],
    { ...owner, controller: new AbortController(), composer: { directLaunch: () => false, setDirectLaunch: vi.fn() } });
  helpers.exit("child", 0, { output: "", acp: { messages: [{ at: 1, sessionUpdate: "agent_message_chunk", content: { type: "text", text: "private reply" } }] } });
  expect(helpers.conversation("child")).toMatchObject([{ prompt: "private question", messages: [{ content: { text: "private reply" } }] }]);
  expect(JSON.stringify([helpers.history, await command("one", "list")])).not.toContain("private");
  helpers.close("child");
  expect(helpers.conversation("child")).toBeUndefined();
});
