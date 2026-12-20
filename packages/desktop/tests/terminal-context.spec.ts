import { afterEach, expect, it, vi } from "vitest";
import { requestConfirmation } from "../src/lib/application-dialogs";
import { rememberWorkflow, forgetContext, terminalViewCommand } from "../src/lib/terminal-context";

vi.mock("../src/lib/application-dialogs", () => ({ requestConfirmation: vi.fn(), requestPrompt: vi.fn() }));

afterEach(() => {
  forgetContext("repo");
  vi.resetAllMocks();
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
