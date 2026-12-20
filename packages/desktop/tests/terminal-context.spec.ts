import { afterEach, expect, it, vi } from "vitest";
import { requestConfirmation } from "../src/lib/application-dialogs";
import { rememberSelection, rememberWorkflow, forgetContext, terminalViewCommand } from "../src/lib/terminal-context";

vi.mock("../src/lib/application-dialogs", () => ({ requestConfirmation: vi.fn(), requestPrompt: vi.fn() }));

afterEach(() => {
  forgetContext("repo");
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

function workflow() {
  const owner = { repoId: "repo", root: "/repo", foreground: () => true, controller: new AbortController() };
  rememberWorkflow("repo", "build.workflow.yaml", {
    run_id: "job", status: "failed", stages: [{ name: "compile", status: "done" }, { name: "test", status: "failed" }],
    output: [{ id: 1, text: "unattributed" }, { id: 2, stage: "compile", text: "compiled" },
      { id: 3, stage: "test", text: "test failure", error: true }],
  });
  const args = ["workflow", "logs", "job", "--stage", "test"];
  return { args, owner };
}

it("keeps output private until approved and excludes unattributed logs from multi-stage results", async () => {
  const { args, owner } = workflow();
  vi.mocked(requestConfirmation).mockResolvedValueOnce(false).mockResolvedValueOnce(true);
  await expect(terminalViewCommand(args, owner, [])).rejects.toThrow("declined");
  await expect(terminalViewCommand(args, owner, [])).resolves.toMatchObject({ lines: ["test failure"] });
});

it("does not share workflow logs with another checkout or a terminal that loses focus", async () => {
  const { args, owner } = workflow();
  await expect(terminalViewCommand(args, { ...owner, repoId: "other" }, [])).rejects.toThrow("recent workflow");
  expect(requestConfirmation).not.toHaveBeenCalled();
  vi.mocked(requestConfirmation).mockResolvedValue(true);
  await expect(terminalViewCommand(args, { ...owner, foreground: () => false }, [])).rejects.toThrow("Select the parent");
  forgetContext("repo");
  await expect(terminalViewCommand(["workflow", "runs"], owner, [])).resolves.toEqual([]);
});

it.each([["show", "large-files", "--path", "../outside"], ["storage", "inspect", "/outside"],
  ["show", "workflow", "C:/outside"], ["show", "file", "folder/../outside"]])(
  "rejects non-repository paths in %s %s", async (...args) => {
    await expect(terminalViewCommand(args, workflow().owner, [])).rejects.toThrow("repository-relative");
  });

it("opens a verified PR and returns bounded review context without its body, patches or comments", async () => {
  const { owner } = workflow();
  const dispatchEvent = vi.fn();
  const rpc = vi.fn(async () => ({ number: 7, title: "Review", head_sha: "a".repeat(40), body: "private",
    changed_files: Array.from({ length: 105 }, (_, i) => ({ path: String(i), patch: "private" })) }));
  vi.stubGlobal("window", { crab: { rpc }, dispatchEvent });
  await expect(terminalViewCommand(["show", "pr", "7"], owner, [])).resolves.toMatchObject({ requested: "pr" });
  expect(dispatchEvent).toHaveBeenCalledWith(expect.objectContaining({ detail: expect.objectContaining({ target: "7", view: "pr" }) }));
  const pr = await terminalViewCommand(["context", "--pr"], owner, []);
  expect(pr).toMatchObject({ number: 7, total: 105, paths: Array.from({ length: 100 }, (_, i) => String(i)) });
  expect(JSON.stringify(pr)).not.toContain("private");
  await expect(terminalViewCommand(["show", "pr", "8"], owner, [])).rejects.toThrow("unavailable");
  expect(dispatchEvent).toHaveBeenCalledTimes(1);
  rememberSelection(owner.repoId, { diff: { comparison: "staged", path: "a b", start: 2, end: 4 } });
  await expect(terminalViewCommand(["context", "--diff"], owner, [])).resolves.toMatchObject({ start: 2, end: 4 });
  await expect(terminalViewCommand(["context", "--diff"], { ...owner, repoId: "other" }, [])).resolves.toBeNull();
});
