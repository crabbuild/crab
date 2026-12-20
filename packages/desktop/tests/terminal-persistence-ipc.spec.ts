import { expect, it } from "vitest";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import { registerTerminalPersistence } from "../services/terminal-persistence";

it.each(["tab", "quick terminal"])("preserves the layout and other scrollback when a %s checkpoint is unreadable", (kind) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "crab-terminal-state-"));
  const handlers = new Map<string, (...args: unknown[]) => unknown>();
  const statePaths = registerTerminalPersistence({
    handle: (name, handler) => { handlers.set(name, handler); }, removeHandler: () => {},
  }, root);
  const owner = "/repository";
  const tab = (id: string) => ({ id, title: id, shell: "/bin/sh", cwd: owner });
  const layout = {
    version: 1, tabs: [tab("healthy"), ...(kind === "tab" ? [tab("unreadable")] : [])],
    splits: [], activeTabIndex: 0,
    ...(kind === "quick terminal" ? { quickTerminal: tab("unreadable") } : {}),
  };
  try {
    handlers.get("crab:term-save-state")!(null, { persistenceKey: owner, layout: { ...layout, agentRuns: [] }, scrollbackData: { healthy: "saved output" } });
    // A directory at the checkpoint path produces a real read failure on
    // every test OS, including privileged runners where chmod is ineffective.
    fs.mkdirSync(path.join(statePaths(owner).scrollbackDir, "unreadable.bin"));
    expect(handlers.get("crab:term-restore-state")!(null, owner, true)).toEqual({ agentRuns: [] });
    expect(handlers.get("crab:term-restore-state")!(null, owner)).toEqual({
      layout, agentRuns: [], scrollbackData: { healthy: "saved output" },
    });
  } finally { fs.rmSync(root, { recursive: true, force: true }); }
});

it("retains bounded workflow identities across restarts without command or log text", () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "crab-checks-"));
  const handlers = new Map<string, (...args: unknown[]) => unknown>();
  const open = () => {
    registerTerminalPersistence({ handle: (name, handler) => { handlers.set(name, handler); }, removeHandler: () => {} }, root);
    return handlers.get("crab:term-checks")!;
  };
  try {
    const save = open();
    const entry = { cwd: root, path: "test.workflow.yaml", stages: ["build"], head: "b".repeat(40), status: "passed", snapshot: "a".repeat(64) };
    for (let id = 0; id <= 32; id++) save(null, root, { ...entry, id: String(id), output: "private", command: "private" });
    const read = open();
    expect(read(null, root)).toEqual(Array.from({ length: 32 }, (_, i) => ({ ...entry, id: String(32 - i) })));
    expect(read(null, root, null)).toEqual(read(null, root));
    expect(read(null, root + "-other")).toEqual([]);
    expect(() => save(null, root, { ...entry, id: "bad", snapshot: "bad" })).toThrow("Invalid workflow evidence");
    expect(fs.readFileSync(path.join(root, "checks.json"), "utf8")).not.toContain("private");
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});
